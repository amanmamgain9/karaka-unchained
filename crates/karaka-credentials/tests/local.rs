//! The local provider, held to dsh's `credentials-local` (`local.spec.ts`,
//! `records.spec.ts`, `review-fixes.spec.ts`): the store over the launch
//! environment, and the store's checks. Every store and `.env` is in a
//! temporary directory of the test's own; the inherited environment is the
//! map each test gives, never the real one.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use karaka_credentials::{
    CredentialInfo, CredentialRecord, CredentialRef, Credentials, LocalConfig, LocalCredentials,
};
use karaka_launch_environment::{LaunchEnvironment, load_layered};

fn tmp() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "karaka-credentials-local-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes a store at `0600`, as dsh's provider writes one.
fn store(dir: &Path, text: &str) -> String {
    let path = dir.join(".credentials.yaml");
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path.to_string_lossy().into_owned()
}

fn environment(project: &Path, home: &Path, inherited: &[(&str, &str)]) -> Arc<LaunchEnvironment> {
    let inherited = inherited
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
    Arc::new(
        load_layered(
            &project.to_string_lossy(),
            &home.to_string_lossy(),
            inherited,
            &mut |_| {},
        )
        .unwrap(),
    )
}

fn load(filename: &str, environment: Arc<LaunchEnvironment>) -> Result<LocalCredentials, String> {
    LocalCredentials::load(filename, environment, &mut |_| {})
}

fn empty() -> Arc<LaunchEnvironment> {
    Arc::new(LaunchEnvironment::inherited(Vec::new()))
}

fn reference(name: &str) -> CredentialRef {
    CredentialRef::new(name).unwrap()
}

#[tokio::test]
async fn the_store_wins_then_the_environment_then_the_project_then_the_home() {
    let home = tmp();
    let project = tmp();
    fs::write(
        home.join(".env"),
        "STORED=home\nEXPORTED=home\nPROJECT=home\nHOME_ONLY=home\n",
    )
    .unwrap();
    fs::write(
        project.join(".env"),
        "STORED=project\nEXPORTED=project\nPROJECT=project\n",
    )
    .unwrap();
    let filename = store(&home, "version: 1\nrefs:\n  STORED: from-file\n");
    let credentials = load(
        &filename,
        environment(
            &project,
            &home,
            &[("STORED", "env"), ("EXPORTED", "env"), ("BLANK", "")],
        ),
    )
    .unwrap();
    for (name, value, source) in [
        ("STORED", "from-file", "file"),
        ("EXPORTED", "env", "env"),
        ("PROJECT", "project", "project-env"),
        ("HOME_ONLY", "home", "user-env"),
    ] {
        let found = credentials
            .resolve(&reference(name))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.value.as_str(), found.source.as_str()),
            (value, source),
            "{name}"
        );
        assert_eq!(
            credentials.describe(&reference(name)),
            CredentialInfo {
                configured: true,
                source: Some(source.into()),
                writable: false,
            }
        );
    }
    // An empty value is no value.
    assert_eq!(
        credentials.resolve(&reference("BLANK")).await.unwrap(),
        None
    );
    assert!(!credentials.describe(&reference("MISSING")).configured);
}

#[test]
fn an_absent_empty_or_comment_only_store_is_empty() {
    let dir = tmp();
    let absent = dir.join("nested").join(".credentials.yaml");
    let credentials = load(&absent.to_string_lossy(), empty()).unwrap();
    assert!(credentials.list_records().is_empty());
    for text in ["", "# only a note\n", "{}\n"] {
        let dir = tmp();
        let credentials = load(&store(&dir, text), empty()).unwrap();
        assert!(
            credentials.resolve_now(&reference("A")).is_none(),
            "{text:?}"
        );
    }
}

#[test]
fn the_store_sits_in_the_harness_home() {
    let env = |name: &str| match name {
        "HOME" => Some("/home/u".to_owned()),
        "DSH_HOME" => Some("/srv/karaka/.karaka".to_owned()),
        _ => None,
    };
    assert_eq!(
        LocalConfig::default().filename(&env),
        "/srv/karaka/.karaka/.credentials.yaml"
    );
    let config = LocalConfig {
        path: Some("/etc/keys.yaml".into()),
        dsh_home: None,
    };
    assert_eq!(config.filename(&env), "/etc/keys.yaml");
    let config = LocalConfig {
        path: None,
        dsh_home: Some("~/elsewhere".into()),
    };
    assert_eq!(config.filename(&env), "/home/u/elsewhere/.credentials.yaml");
}

#[test]
fn a_store_others_can_read_is_refused_before_it_is_read() {
    let dir = tmp();
    let filename = store(&dir, "version: 1\nrefs:\n  A: secret-value\n");
    fs::set_permissions(&filename, fs::Permissions::from_mode(0o644)).unwrap();
    let error = load(&filename, empty()).unwrap_err();
    assert_eq!(
        error,
        format!(
            "credentials-local: {filename} is readable beyond its owner (mode 644); run \
             \"chmod 600 {filename}\" before starting again"
        )
    );
    // An absent store under a file, not a directory, can't be.
    let file = dir.join("plain");
    fs::write(&file, "").unwrap();
    let under = file.join(".credentials.yaml");
    let error = load(&under.to_string_lossy(), empty()).unwrap_err();
    assert!(error.contains("ot a directory"), "{error}");
}

#[test]
fn documents_dsh_refuses_are_refused_in_its_words_without_their_values() {
    for (text, expected) in [
        (
            "A: secret-value\n",
            "uses the pre-release flat layout. Add `version: 1` and nest the existing 1 entry under `refs:`. No values need to change.",
        ),
        (
            "version: 2\n",
            "declares version 2; this build reads version 1",
        ),
        ("- a\n- b\n", "must be a mapping"),
        (
            "version: 1\nrefs: [a]\n",
            "\"refs\" in {f} must be a mapping",
        ),
        (
            "version: 1\nrefs:\n  A: 42\n",
            "the value for \"A\" in {f} must be a string",
        ),
        (
            "version: 1\nrefs:\n  A: ''\n",
            "the value for \"A\" in {f} is empty; remove the key instead",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    kind: api-key\n    token: x\n",
            "record \"llm-pi-ai/openai\" in {f} has unknown field \"token\"",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    key: secret-value\n",
            "record \"llm-pi-ai/openai\" in {f} has no kind",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    kind: oauth\n",
            "record \"llm-pi-ai/openai\" in {f} has unknown kind \"oauth\"",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    kind: grant\n",
            "record \"llm-pi-ai/openai\" in {f} has no payload",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    kind: grant\n    payload: { expires: .inf }\n",
            "record \"llm-pi-ai/openai\" payload in {f} holds a non-finite number",
        ),
        (
            "version: 1\nrecords:\n  llm-pi-ai/openai:\n    kind: api-key\n    env: { AWS_PROFILE: '' }\n",
            "record \"llm-pi-ai/openai\" env \"AWS_PROFILE\" in {f} must be a non-empty string",
        ),
    ] {
        let dir = tmp();
        let filename = store(&dir, text);
        let error = load(&filename, empty()).unwrap_err();
        let detail = expected.replace("{f}", &filename);
        let wanted = if expected.contains("{f}") {
            format!("credentials-local: {detail}")
        } else {
            format!("credentials-local: {filename} {detail}")
        };
        assert_eq!(error, wanted, "{text:?}");
        assert!(!error.contains("secret-value"), "{error}");
    }
    // Names outside the grammars.
    for (text, expected) in [
        (
            "version: 1\nrefs:\n  9A: x\n",
            "credential ref \"9A\" must match /^[A-Za-z_][A-Za-z0-9_]*$/",
        ),
        (
            "version: 1\nrecords:\n  nokey: { kind: api-key }\n",
            "credential key \"nokey\" must be \"<scope>/<id>\"",
        ),
        (
            "version: 1\nrecords:\n  Llm/x: { kind: api-key }\n",
            "credential key segment \"Llm\" must match /^[a-z][a-z0-9-]*$/",
        ),
    ] {
        let dir = tmp();
        assert_eq!(load(&store(&dir, text), empty()).unwrap_err(), expected);
    }
}

#[test]
fn malformed_yaml_and_duplicate_keys_give_a_position_not_the_line() {
    let dir = tmp();
    let filename = store(
        &dir,
        "version: 1\nrefs:\n  A: secret-value\n  A: other-secret\n",
    );
    let error = load(&filename, empty()).unwrap_err();
    assert!(
        error.starts_with(&format!(
            "credentials-local: invalid document at {filename}: DUPLICATE_KEY at line "
        )),
        "{error}"
    );
    assert!(!error.contains("secret"), "{error}");
    let dir = tmp();
    let filename = store(&dir, "version: 1\nrefs:\n  A: [unclosed secret-value\n");
    let error = load(&filename, empty()).unwrap_err();
    assert!(
        error.starts_with(&format!(
            "credentials-local: invalid document at {filename}: "
        )),
        "{error}"
    );
    assert!(!error.contains("secret-value"), "{error}");
}

#[test]
fn records_are_read_and_unknown_top_level_keys_warned_about() {
    let dir = tmp();
    let filename = store(
        &dir,
        "version: 1\n\
         other_tool_token: kept\n\
         records:\n  \
           llm-pi-ai/openai-codex:\n    kind: grant\n    payload: { type: oauth, expires: 1786000000000 }\n  \
           llm-pi-ai/amazon-bedrock:\n    kind: api-key\n    env: { AWS_PROFILE: prod }\n  \
           llm-pi-ai/amazon-bedrock-dev:\n    kind: api-key\n",
    );
    let mut warnings = Vec::new();
    let credentials = LocalCredentials::load(&filename, empty(), &mut |line| {
        warnings.push(line.to_owned())
    })
    .unwrap();
    assert_eq!(
        warnings,
        [format!(
            "credentials-local: ignoring unknown top-level keys \"other_tool_token\" in {filename}; only `refs` and `records` entries resolve"
        )]
    );
    assert_eq!(
        credentials.list_records(),
        [
            ("llm-pi-ai/amazon-bedrock", "api-key"),
            ("llm-pi-ai/amazon-bedrock-dev", "api-key"),
            ("llm-pi-ai/openai-codex", "grant"),
        ]
    );
    let Some(CredentialRecord::Grant(payload)) = credentials.read_record("llm-pi-ai/openai-codex")
    else {
        panic!("a grant");
    };
    assert_eq!(payload["expires"], 1786000000000_u64);
    let Some(CredentialRecord::ApiKey(record)) =
        credentials.read_record("llm-pi-ai/amazon-bedrock")
    else {
        panic!("an api-key record");
    };
    assert_eq!(record.key, None);
    assert_eq!(record.env.as_ref().unwrap()["AWS_PROFILE"], "prod");
    // A record never resolves a reference.
    assert!(credentials.resolve_now(&reference("AWS_PROFILE")).is_none());
}
