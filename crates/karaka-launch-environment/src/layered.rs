//! The launch environment: the inherited process environment over the
//! invoking directory's `.env` over the harness home's `.env`, each value
//! with the layer that gave it. (dsh: `createLaunchEnvironmentSnapshot` in
//! `util/launch-environment/src/index.ts`, and `loadLayeredEnv` and
//! `readEnvLayer` in `boot/app-boot/src/index.ts:136-259`.)

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::Path;

use crate::dotenv::parse_env;
use crate::home::absolute;

/// Which layer a value came from. (dsh: `LaunchEnvironmentSource`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// The environment the process was launched with.
    Process,
    /// The invoking directory's `.env`.
    ProjectEnv,
    /// The harness home's `.env`.
    UserEnv,
}

impl Source {
    /// dsh's name for it, also the credential source a value reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::ProjectEnv => "project-env",
            Self::UserEnv => "user-env",
        }
    }

    /// Highest first. (dsh: `SOURCE_ORDER`.)
    pub const ORDER: [Source; 3] = [Self::Process, Self::ProjectEnv, Self::UserEnv];
}

/// One variable's value and where it came from. (dsh:
/// `LaunchEnvironmentEntry`.)
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub value: String,
    pub source: Source,
    /// The `.env` file, for a file's value.
    pub path: Option<String>,
}

// A value may be a secret, so it's never printed.
impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("value", &"<redacted>")
            .field("source", &self.source)
            .field("path", &self.path)
            .finish()
    }
}

struct Layer {
    source: Source,
    path: Option<String>,
    values: HashMap<String, String>,
}

/// One run's environment, fixed when it was read. (dsh:
/// `LaunchEnvironmentSnapshot`.) Names are exact, as on POSIX; dsh folds
/// their case only on Windows.
pub struct LaunchEnvironment {
    layers: Vec<Layer>,
    /// What the files add, in the order they were read, for
    /// [`materialize`](Self::materialize).
    added: Vec<(String, String)>,
}

impl fmt::Debug for LaunchEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchEnvironment")
            .field(
                "layers",
                &self
                    .layers
                    .iter()
                    .map(|layer| (layer.source, &layer.path))
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl LaunchEnvironment {
    /// The inherited environment alone, as dsh's `launchEnvironmentOf`
    /// gives without a launcher's snapshot.
    pub fn inherited(process: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            layers: vec![Layer {
                source: Source::Process,
                path: None,
                values: process.into_iter().collect(),
            }],
            added: Vec::new(),
        }
    }

    /// `name`'s value from the highest layer that has it. (dsh: `get`.)
    pub fn get(&self, name: &str) -> Option<Entry> {
        self.get_from(name, &Source::ORDER)
    }

    /// `name`'s value from the highest of `sources` that has it. (dsh:
    /// `getFrom`.)
    pub fn get_from(&self, name: &str, sources: &[Source]) -> Option<Entry> {
        Source::ORDER
            .iter()
            .filter(|source| sources.contains(source))
            .find_map(|source| {
                let layer = self.layers.iter().find(|layer| layer.source == *source)?;
                Some(Entry {
                    value: layer.values.get(name)?.clone(),
                    source: *source,
                    path: layer.path.clone(),
                })
            })
    }

    /// The files' values the inherited environment doesn't have, to set in
    /// the process, as dsh's `loadLayeredEnv` sets them in `process.env`:
    /// a project value over a home one, never over an inherited one.
    pub fn materialize(&self) -> &[(String, String)] {
        &self.added
    }
}

/// Why the launch can't go on. (dsh: the `Error` `readEnvLayer` throws.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchError(pub String);

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchError {}

/// Reads the two `.env` files over the inherited environment. (dsh:
/// `loadLayeredEnv`.)
///
/// `cwd` is the invoking directory and `home` the harness home, both
/// absolute; when they are the same directory its file is read once, as
/// the project's. Both files are checked before either is used. A file
/// that isn't there is skipped; one that can't be read is told to `warn`
/// (`failed to load .env: …`) and skipped.
///
/// # Errors
///
/// A file that sets a variable only the launching environment may set, in
/// dsh's words.
pub fn load_layered(
    cwd: &str,
    home: &str,
    inherited: impl IntoIterator<Item = (String, String)>,
    warn: &mut dyn FnMut(&str),
) -> Result<LaunchEnvironment, LaunchError> {
    let cwd = absolute(cwd);
    let home = absolute(home);
    let inherited: HashMap<String, String> = inherited.into_iter().collect();
    let project = read_layer(&cwd, &home, warn)?;
    let user = if home == cwd {
        None
    } else {
        read_layer(&home, &home, warn)?
    };
    let mut added: Vec<(String, String)> = Vec::new();
    for (_, entries) in project.iter().chain(user.iter()) {
        for (name, value) in entries {
            if !inherited.contains_key(name) && !added.iter().any(|(added, _)| added == name) {
                added.push((name.clone(), value.clone()));
            }
        }
    }
    let mut layers = vec![Layer {
        source: Source::Process,
        path: None,
        values: inherited,
    }];
    for (source, layer) in [(Source::ProjectEnv, project), (Source::UserEnv, user)] {
        if let Some((path, entries)) = layer {
            layers.push(Layer {
                source,
                path: Some(path),
                values: entries.into_iter().collect(),
            });
        }
    }
    Ok(LaunchEnvironment { layers, added })
}

type ReadLayer = Option<(String, Vec<(String, String)>)>;

/// One directory's `.env`, checked, not applied. (dsh: `readEnvLayer`.)
fn read_layer(dir: &str, home: &str, warn: &mut dyn FnMut(&str)) -> Result<ReadLayer, LaunchError> {
    let path = Path::new(dir).join(".env").to_string_lossy().into_owned();
    let is_home = dir == home;
    let content = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            warn(&format!("failed to load .env: {error}"));
            return Ok(None);
        }
    };
    let entries = parse_env(&content);
    for (name, _) in &entries {
        if !is_bootstrap_only(name) {
            continue;
        }
        let proxy = HOME_LAYER_PROXY_NAMES.contains(&name.to_uppercase().as_str());
        if is_home && proxy {
            continue;
        }
        let remedy = if proxy {
            let home_env = Path::new(home).join(".env");
            format!(
                "export {name}, or put it in {}, which does not travel with a repository",
                home_env.display()
            )
        } else {
            format!("export {name} instead of putting it in a .env file")
        };
        return Err(LaunchError(format!(
            "{path} sets \"{name}\", which only the launching environment may set (it decides how \
             this process starts, where its code and instructions load from, or how it reaches \
             the network); {remedy}"
        )));
    }
    Ok(Some((path, entries)))
}

/// Names no `.env` may set. (dsh: `BOOTSTRAP_NAMES`.)
const BOOTSTRAP_NAMES: [&str; 49] = [
    // Process launch and module resolution.
    "PATH",
    "HOME",
    "USERPROFILE",
    "SHELL",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    // Interpreter startup hooks.
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "BASHOPTS",
    "PERL5OPT",
    "PERL5LIB",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "PYTHONHOME",
    // Version-control hooks, config redirects, and ambient command selectors.
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_EDITOR",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_COUNT",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "BROWSER",
    // Network reach and trust.
    "DEEPSEEK_BASE_URL",
    "DEEPSEEK_SEARCH_BASE_URL",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_TLS_REJECT_UNAUTHORIZED",
];

/// Name prefixes no `.env` may set. (dsh: `BOOTSTRAP_PREFIXES`.)
const BOOTSTRAP_PREFIXES: [&str; 4] = ["DSH_", "XDG_", "DYLD_", "BASH_FUNC_"];

/// The bootstrap names the harness home's `.env` alone may set: a proxy
/// chooses where traffic goes, not what is trusted. (dsh:
/// `HOME_LAYER_PROXY_NAMES`.)
const HOME_LAYER_PROXY_NAMES: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];

/// (dsh: `isBootstrapOnly`.)
fn is_bootstrap_only(name: &str) -> bool {
    let upper = name.to_uppercase();
    BOOTSTRAP_NAMES.contains(&upper.as_str())
        || BOOTSTRAP_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}
