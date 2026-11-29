//! The harness home and the shared agent home, resolved as dsh resolves
//! them. (dsh: `@deepseek-ai/dsh-home-paths`, `util/home-paths/src/index.ts`.)

use std::path::{Component, Path, PathBuf};

/// The variable that moves the harness home. (dsh: `DSH_HOME_ENV`.)
pub const DSH_HOME_ENV: &str = "DSH_HOME";
/// The variable that moves the shared agent home. (dsh: `AGENTS_HOME_ENV`.)
pub const AGENTS_HOME_ENV: &str = "DSH_AGENTS_HOME";

/// The harness home: `configured`, else `$DSH_HOME` unless blank, else
/// `~/.dsh`, with `~` expanded and made absolute. (dsh: `resolveDshHome`.)
pub fn resolve_dsh_home(configured: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> String {
    resolve_root(configured, env, DSH_HOME_ENV, ".dsh")
}

/// The shared agent home: `configured`, else `$DSH_AGENTS_HOME` unless
/// blank, else `~/.agents`. (dsh: `resolveAgentsHome`.)
pub fn resolve_agents_home(
    configured: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> String {
    resolve_root(configured, env, AGENTS_HOME_ENV, ".agents")
}

/// dsh's `resolveRoot`. The user's home is `$HOME`, Node's `os.homedir()`
/// on POSIX.
fn resolve_root(
    configured: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    env_name: &str,
    default: &str,
) -> String {
    let home = env("HOME").unwrap_or_else(|| "/".into());
    let chosen = configured
        .map(str::to_owned)
        .or_else(|| env(env_name).filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| join(&home, default));
    absolute(&expand_home(&chosen, &home))
}

/// `path` joined to `child`.
pub fn join(path: &str, child: &str) -> String {
    Path::new(path).join(child).to_string_lossy().into_owned()
}

/// `~`, `~/` and `~\` against `home`. (dsh: `expandHomePath`.)
pub fn expand_home(path: &str, home: &str) -> String {
    if path == "~" {
        return home.to_owned();
    }
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => join(home, rest),
        None => path.to_owned(),
    }
}

/// `path` made absolute against the process's directory, with `.` and `..`
/// resolved by name, as Node's `path.resolve`.
pub fn absolute(path: &str) -> String {
    let path = Path::new(path);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut normal = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other.as_os_str()),
        }
    }
    normal.to_string_lossy().into_owned()
}
