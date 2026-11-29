//! The local provider: the store `$DSH_HOME/.credentials.yaml` over the
//! launch environment. (dsh: `LocalCredentialProvider`,
//! `credentials/credentials-local/src/index.ts`.)
//!
//! A reference resolves from the first layer that has a non-empty value:
//!
//! 1. the store's `refs` (source `file`);
//! 2. the inherited process environment (`env`);
//! 3. the invoking directory's `.env` (`project-env`);
//! 4. the harness home's `.env` (`user-env`).
//!
//! The store is read once, when the provider loads, with dsh's checks: a
//! file others can read is refused before it is read, a document must be a
//! mapping with `version: 1` (an empty one is an empty store), `refs` maps
//! reference names to non-empty strings, `records` maps `<scope>/<id>` keys
//! to `api-key` or `grant` records, and any other top-level key is kept on
//! disk, warned about, and resolves nothing. No message ever quotes a value.
//!
//! Not ported yet: writes (`set`, `unset`, `modifyRecord`, `deleteRecord`,
//! with dsh's comment-preserving patch, lock and atomic `0600` write), the
//! watcher that reloads external edits, and the in-place upgrade of dsh's
//! pre-release flat layout, which is refused with dsh's message instead.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;

use karaka_launch_environment::{LaunchEnvironment, Source, join, resolve_dsh_home};
use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

use crate::{CredentialFuture, CredentialRef, Credentials, ResolvedCredential};

/// The store's name in the harness home. (dsh: `CREDENTIALS_FILENAME`.)
pub const CREDENTIALS_FILENAME: &str = ".credentials.yaml";

/// The layout this build reads. (dsh: `DOCUMENT_VERSION`.)
pub const DOCUMENT_VERSION: i64 = 1;

/// What a record key's segments must match. (dsh: `KEY_SEGMENT_PATTERN`.)
pub const KEY_SEGMENT_PATTERN: &str = "/^[a-z][a-z0-9-]*$/";

/// Where the store is. (dsh: `Config`, without `watch` and `debounceMs`,
/// which wait on the watcher.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalConfig {
    /// The store's path; `<harness home>/.credentials.yaml` without it.
    pub path: Option<String>,
    /// The harness home when `path` is absent; `$DSH_HOME` or `~/.dsh`
    /// without it.
    pub dsh_home: Option<String>,
}

impl LocalConfig {
    /// The store's absolute path. (dsh: `resolveSpec`.)
    pub fn filename(&self, env: &dyn Fn(&str) -> Option<String>) -> String {
        let path = match &self.path {
            Some(path) => path.clone(),
            None => join(
                &resolve_dsh_home(self.dsh_home.as_deref(), env),
                CREDENTIALS_FILENAME,
            ),
        };
        karaka_launch_environment::absolute(&path)
    }
}

/// A credential the harness understands: a key, provider environment
/// values, both, or neither. (dsh: `ApiKeyRecord`.)
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKeyRecord {
    pub key: Option<String>,
    pub env: Option<BTreeMap<String, String>>,
}

/// One stored record. (dsh: `CredentialRecord`.)
#[derive(Clone, PartialEq)]
pub enum CredentialRecord {
    ApiKey(ApiKeyRecord),
    /// One authorization grant's product, kept as its owner wrote it.
    /// (dsh: `GrantRecord`.)
    Grant(Value),
}

impl CredentialRecord {
    /// `api-key` or `grant`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ApiKey(_) => "api-key",
            Self::Grant(_) => "grant",
        }
    }
}

// Records hold secrets, so they're never printed.
impl fmt::Debug for CredentialRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CredentialRecord({})", self.kind())
    }
}

/// What a reference's lookup would find, never its value. (dsh:
/// `CredentialInfo`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    pub configured: bool,
    /// The layer that gives the value; `None` while unconfigured.
    pub source: Option<String>,
    /// Whether the provider can write it. dsh's local provider can write
    /// every reference; Karaka's can't yet, so this is false.
    pub writable: bool,
}

/// The store, as one load read it, over the launch environment.
pub struct LocalCredentials {
    filename: String,
    refs: BTreeMap<String, String>,
    records: BTreeMap<String, CredentialRecord>,
    environment: Arc<LaunchEnvironment>,
}

impl fmt::Debug for LocalCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalCredentials")
            .field("filename", &self.filename)
            .field("refs", &self.refs.keys().collect::<Vec<_>>())
            .field("records", &self.records.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl LocalCredentials {
    /// Reads the store at `filename`, if it is there. An absent store is an
    /// empty one. Unknown top-level keys are told to `warn`. (dsh:
    /// `loadInitial`.)
    ///
    /// # Errors
    ///
    /// A store others can read, one that can't be read or isn't a valid
    /// document, in dsh's words, each prefixed `credentials-local: `.
    pub fn load(
        filename: &str,
        environment: Arc<LaunchEnvironment>,
        warn: &mut dyn FnMut(&str),
    ) -> Result<Self, String> {
        check_owner_only(filename)?;
        let text = match std::fs::read(filename) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("credentials-local: {filename}: {error}")),
        };
        let document = match text {
            Some(text) => parse_document(&text, filename)?,
            None => Document::default(),
        };
        if !document.ignored_keys.is_empty() {
            let keys: Vec<String> = document
                .ignored_keys
                .iter()
                .map(|key| Value::String(key.clone()).to_string())
                .collect();
            warn(&format!(
                "credentials-local: ignoring unknown top-level keys {} in {filename}; only `refs` \
                 and `records` entries resolve",
                keys.join(", ")
            ));
        }
        Ok(Self {
            filename: filename.to_owned(),
            refs: document.refs,
            records: document.records,
            environment,
        })
    }

    /// The store's path.
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// The value, from the highest layer that has one. (dsh: `resolve`.)
    pub fn resolve_now(&self, reference: &CredentialRef) -> Option<ResolvedCredential> {
        let name = reference.as_str();
        if let Some(value) = self.refs.get(name) {
            return Some(ResolvedCredential {
                value: value.clone(),
                source: "file".into(),
            });
        }
        let nonempty = |sources: &[Source]| {
            self.environment
                .get_from(name, sources)
                .filter(|entry| !entry.value.is_empty())
        };
        if let Some(entry) = nonempty(&[Source::Process]) {
            return Some(ResolvedCredential {
                value: entry.value,
                source: "env".into(),
            });
        }
        nonempty(&[Source::ProjectEnv, Source::UserEnv]).map(|entry| ResolvedCredential {
            value: entry.value,
            source: entry.source.as_str().into(),
        })
    }

    /// Whether a reference is configured, and from where. (dsh:
    /// `describe`.)
    pub fn describe(&self, reference: &CredentialRef) -> CredentialInfo {
        let found = self.resolve_now(reference);
        CredentialInfo {
            configured: found.is_some(),
            source: found.map(|found| found.source),
            writable: false,
        }
    }

    /// The record at `key`, if stored. (dsh: `readRecord`.)
    pub fn read_record(&self, key: &str) -> Option<&CredentialRecord> {
        self.records.get(key)
    }

    /// Every stored record's key and kind. (dsh: `listRecords`.)
    pub fn list_records(&self) -> Vec<(&str, &'static str)> {
        self.records
            .iter()
            .map(|(key, record)| (key.as_str(), record.kind()))
            .collect()
    }
}

impl Credentials for LocalCredentials {
    fn resolve<'a>(&'a self, reference: &'a CredentialRef) -> CredentialFuture<'a> {
        let found = self.resolve_now(reference);
        Box::pin(async move { Ok(found) })
    }
}

/// Refuses a store others can read, before reading it; an absent one must
/// still sit under a directory. (dsh: `assertOwnerOnly`.)
fn check_owner_only(filename: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(filename) {
        Ok(metadata) => {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(format!(
                    "credentials-local: {filename} is readable beyond its owner (mode {:o}); run \
                     \"chmod 600 {filename}\" before starting again",
                    mode & 0o777
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // dsh's `canonicalizeWatchPath`: the nearest ancestor that
            // exists must be a directory.
            let mut ancestor = Path::new(filename).parent();
            while let Some(dir) = ancestor {
                match std::fs::metadata(dir) {
                    Ok(metadata) if metadata.is_dir() => return Ok(()),
                    Ok(_) => {
                        return Err(format!(
                            "credentials-local: {filename}: {} is not a directory",
                            dir.display()
                        ));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        ancestor = dir.parent();
                    }
                    Err(error) => return Err(format!("credentials-local: {filename}: {error}")),
                }
            }
            Ok(())
        }
        Err(error) => Err(format!("credentials-local: {filename}: {error}")),
    }
}

/// One parsed store. (dsh: `CredentialsDocument`.)
#[derive(Default)]
struct Document {
    refs: BTreeMap<String, String>,
    records: BTreeMap<String, CredentialRecord>,
    ignored_keys: Vec<String>,
}

/// Parses one store, refusing anything inside `refs` and `records` it
/// can't use. (dsh: `parseCredentialsDocument`.)
fn parse_document(text: &str, filename: &str) -> Result<Document, String> {
    let documents = YamlLoader::load_from_str(text).map_err(|error| {
        // dsh prints the parser's code and position, never its message,
        // which could quote a secret. `yaml-rust2`'s messages are fixed
        // phrases, except a duplicate key's, which names the key; that one
        // is given dsh's code.
        let info = if error.info().ends_with("duplicated key in mapping") {
            "DUPLICATE_KEY"
        } else {
            error.info()
        };
        format!(
            "credentials-local: invalid document at {filename}: {info} at line {}, column {}",
            error.marker().line(),
            error.marker().col()
        )
    })?;
    if documents.len() > 1 {
        return Err(format!(
            "credentials-local: invalid document at {filename}: MULTIPLE_DOCS"
        ));
    }
    let root = match documents.into_iter().next() {
        None | Some(Yaml::Null) => return Ok(Document::default()),
        Some(Yaml::Hash(root)) => root,
        Some(_) => return Err(format!("credentials-local: {filename} must be a mapping")),
    };
    if root.is_empty() {
        return Ok(Document::default());
    }
    let keys: Vec<String> = root.keys().map(key_text).collect();
    let field = |name: &str| root.get(&Yaml::String(name.into()));
    let Some(version) = field("version") else {
        let count = keys.len();
        return Err(format!(
            "credentials-local: {filename} uses the pre-release flat layout. Add `version: \
             {DOCUMENT_VERSION}` and nest the existing {count} {} under `refs:`. No values need \
             to change.",
            if count == 1 { "entry" } else { "entries" }
        ));
    };
    // JavaScript has one number type: `1.0` is version 1 too.
    let is_current = match version {
        Yaml::Integer(value) => *value == DOCUMENT_VERSION,
        Yaml::Real(text) => parse_real(text) == Some(1.0),
        _ => false,
    };
    if !is_current {
        return Err(format!(
            "credentials-local: {filename} declares version {}; this build reads version \
             {DOCUMENT_VERSION}",
            to_json(version, "version")
                .map_or_else(|_| "null".to_owned(), |value| value.to_string())
        ));
    }
    Ok(Document {
        refs: parse_refs(field("refs"), filename)?,
        records: parse_records(field("records"), filename)?,
        ignored_keys: keys
            .into_iter()
            .filter(|key| !matches!(key.as_str(), "version" | "refs" | "records"))
            .collect(),
    })
}

/// A mapping key as JavaScript would name it.
fn key_text(key: &Yaml) -> String {
    match key {
        Yaml::String(text) | Yaml::Real(text) => text.clone(),
        Yaml::Integer(value) => value.to_string(),
        Yaml::Boolean(value) => value.to_string(),
        Yaml::Null => "null".into(),
        _ => "[object Object]".into(),
    }
}

/// One section as a mapping; absent and null are empty. (dsh: `asSection`.)
fn section<'a>(
    value: Option<&'a Yaml>,
    name: &str,
    filename: &str,
) -> Result<Vec<(String, &'a Yaml)>, String> {
    match value {
        None | Some(Yaml::Null) => Ok(Vec::new()),
        Some(Yaml::Hash(entries)) => Ok(entries
            .iter()
            .map(|(key, value)| (key_text(key), value))
            .collect()),
        Some(_) => Err(format!(
            "credentials-local: \"{name}\" in {filename} must be a mapping"
        )),
    }
}

/// (dsh: `parseRefs`.)
fn parse_refs(value: Option<&Yaml>, filename: &str) -> Result<BTreeMap<String, String>, String> {
    let mut refs = BTreeMap::new();
    for (key, value) in section(value, "refs", filename)? {
        CredentialRef::new(key.as_str()).map_err(|error| error.to_string())?;
        let Yaml::String(value) = value else {
            return Err(format!(
                "credentials-local: the value for \"{key}\" in {filename} must be a string"
            ));
        };
        if value.is_empty() {
            return Err(format!(
                "credentials-local: the value for \"{key}\" in {filename} is empty; remove the key \
                 instead"
            ));
        }
        refs.insert(key, value.clone());
    }
    Ok(refs)
}

/// (dsh: `parseRecords`, with `parseCredentialKey`.)
fn parse_records(
    value: Option<&Yaml>,
    filename: &str,
) -> Result<BTreeMap<String, CredentialRecord>, String> {
    let mut records = BTreeMap::new();
    for (key, value) in section(value, "records", filename)? {
        check_record_key(&key)?;
        let record = parse_record(&key, value, filename)?;
        records.insert(key, record);
    }
    Ok(records)
}

/// (dsh: `parseCredentialKey` and `credentialKey`.)
fn check_record_key(key: &str) -> Result<(), String> {
    let segments: Vec<&str> = key.split('/').collect();
    let [scope, id] = segments[..] else {
        return Err(format!("credential key \"{key}\" must be \"<scope>/<id>\""));
    };
    for segment in [scope, id] {
        let mut chars = segment.chars();
        let valid = chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|rest| rest.is_ascii_lowercase() || rest.is_ascii_digit() || rest == '-');
        if !valid {
            return Err(format!(
                "credential key segment \"{segment}\" must match {KEY_SEGMENT_PATTERN}"
            ));
        }
    }
    Ok(())
}

/// (dsh: `parseRecord`.)
fn parse_record(key: &str, value: &Yaml, filename: &str) -> Result<CredentialRecord, String> {
    let Yaml::Hash(fields) = value else {
        return Err(format!(
            "credentials-local: record \"{key}\" in {filename} must be a mapping"
        ));
    };
    let get = |name: &str| fields.get(&Yaml::String(name.into()));
    let names: Vec<String> = fields.keys().map(key_text).collect();
    let check_fields =
        |allowed: &[&str]| match names.iter().find(|name| !allowed.contains(&name.as_str())) {
            Some(field) => Err(format!(
                "credentials-local: record \"{key}\" in {filename} has unknown field \"{field}\""
            )),
            None => Ok(()),
        };
    match get("kind") {
        Some(Yaml::String(kind)) if kind == "api-key" => {
            check_fields(&["kind", "key", "env"])?;
            let api_key = match get("key") {
                None => None,
                Some(Yaml::String(value)) if !value.is_empty() => Some(value.clone()),
                Some(_) => {
                    return Err(format!(
                        "credentials-local: record \"{key}\" in {filename} has a non-string or \
                         empty key"
                    ));
                }
            };
            let env = match get("env") {
                None => None,
                Some(Yaml::Hash(entries)) => {
                    let mut env = BTreeMap::new();
                    for (name, value) in entries {
                        let name = key_text(name);
                        CredentialRef::new(name.as_str()).map_err(|error| error.to_string())?;
                        match value {
                            Yaml::String(value) if !value.is_empty() => {
                                env.insert(name, value.clone());
                            }
                            _ => {
                                return Err(format!(
                                    "credentials-local: record \"{key}\" env \"{name}\" in \
                                     {filename} must be a non-empty string"
                                ));
                            }
                        }
                    }
                    Some(env)
                }
                Some(_) => {
                    return Err(format!(
                        "credentials-local: record \"{key}\" in {filename} has a non-mapping env"
                    ));
                }
            };
            Ok(CredentialRecord::ApiKey(ApiKeyRecord { key: api_key, env }))
        }
        Some(Yaml::String(kind)) if kind == "grant" => {
            check_fields(&["kind", "payload"])?;
            let Some(payload) = get("payload") else {
                return Err(format!(
                    "credentials-local: record \"{key}\" in {filename} has no payload"
                ));
            };
            let where_ = format!("record \"{key}\" payload in {filename}");
            Ok(CredentialRecord::Grant(to_json(payload, &where_)?))
        }
        None => Err(format!(
            "credentials-local: record \"{key}\" in {filename} has no kind"
        )),
        Some(kind) => Err(format!(
            "credentials-local: record \"{key}\" in {filename} has unknown kind {}",
            to_json(kind, "kind").map_or_else(|_| "null".to_owned(), |v| v.to_string())
        )),
    }
}

/// A YAML value as JSON, refusing what JSON can't hold. (dsh:
/// `assertJsonValue`.)
fn to_json(value: &Yaml, where_: &str) -> Result<Value, String> {
    Ok(match value {
        Yaml::Null => Value::Null,
        Yaml::Boolean(value) => Value::Bool(*value),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Integer(value) => Value::Number((*value).into()),
        Yaml::Real(text) => {
            let number = parse_real(text);
            match number.and_then(Number::from_f64) {
                Some(number) => Value::Number(number),
                None => {
                    return Err(format!(
                        "credentials-local: {where_} holds a non-finite number"
                    ));
                }
            }
        }
        Yaml::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| to_json(item, where_))
                .collect::<Result<_, _>>()?,
        ),
        Yaml::Hash(entries) => {
            let mut object = Map::new();
            for (key, value) in entries {
                object.insert(key_text(key), to_json(value, where_)?);
            }
            Value::Object(object)
        }
        Yaml::Alias(_) | Yaml::BadValue => {
            return Err(format!(
                "credentials-local: {where_} holds a value JSON cannot represent"
            ));
        }
    })
}

/// A YAML float, `.inf` and `.nan` included.
fn parse_real(text: &str) -> Option<f64> {
    match text {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => Some(f64::NAN),
        _ => text.parse().ok(),
    }
}
