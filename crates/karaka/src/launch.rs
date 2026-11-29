//! What a run reads before it starts: the `.env` layers, as dsh's CLI
//! reads them for a profile run (`apps/cli/src/bin.ts:36`), and the local
//! credential store over them, as Karaka's profile mounts
//! `credentials-local` (`packages/karaka/agent/cordis.patch.yml:7-8`).

use std::sync::{Arc, OnceLock};

use karaka_credentials::{
    CredentialRef, Credentials, EnvCredentials, LocalConfig, LocalCredentials,
};
use karaka_launch_environment::{load_layered, resolve_dsh_home};

/// The references the model providers' keys are, which dsh's adapters
/// resolve through the credentials service as their `apiKeyEnv`
/// (`llm-deepseek-api-key/src/index.ts:19-34`, `llm-pi-ai/src/index.ts:190-210`).
const MODEL_KEYS: [&str; 3] = ["ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY"];

static CREDENTIALS: OnceLock<Arc<LocalCredentials>> = OnceLock::new();

/// Reads the `.env` layers, sets the files' values in the process
/// environment where it has none, and loads the credential store. (dsh:
/// `loadLayeredEnv`, then `credentials-local`'s activation.)
///
/// Call it once, from `main`, while the process has one thread.
pub fn start() -> Result<(), String> {
    let lookup = |name: &str| std::env::var(name).ok();
    let home = resolve_dsh_home(None, &lookup);
    let cwd = std::env::current_dir()
        .map_err(|error| format!("couldn't read the working directory: {error}"))?;
    let inherited = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    let environment = load_layered(&cwd.to_string_lossy(), &home, inherited, &mut |line| {
        eprintln!("karaka: {line}")
    })
    .map_err(|error| error.to_string())?;
    for (name, value) in environment.materialize() {
        // SAFETY: called from `main` before the async runtime starts, while
        // this is the process's only thread, so nothing reads the
        // environment concurrently.
        unsafe { std::env::set_var(name, value) };
    }
    let filename = LocalConfig::default().filename(&lookup);
    let credentials = LocalCredentials::load(&filename, Arc::new(environment), &mut |line| {
        eprintln!("karaka: {line}")
    })?;
    let _ = CREDENTIALS.set(Arc::new(credentials));
    Ok(())
}

/// The credentials a run resolves through: the local store over the
/// launch environment, or, before [`start`], the process environment.
pub fn credentials() -> Arc<dyn Credentials> {
    match CREDENTIALS.get() {
        Some(credentials) => Arc::clone(credentials) as Arc<dyn Credentials>,
        None => Arc::new(EnvCredentials::new()),
    }
}

/// A credential reference a provider row names, through the local
/// store over the launch environment, as dsh's adapters resolve their
/// `apiKeyEnv`.
pub fn credential(name: &str) -> Option<String> {
    let reference = CredentialRef::new(name).ok()?;
    match CREDENTIALS.get() {
        Some(credentials) => credentials.resolve_now(&reference).map(|found| found.value),
        None => std::env::var(name).ok(),
    }
}

/// One setting: a model key through the credentials, as dsh's adapters
/// resolve theirs; anything else from the process environment.
pub fn setting(name: &str) -> Option<String> {
    if let (Some(credentials), true) = (CREDENTIALS.get(), MODEL_KEYS.contains(&name)) {
        let reference = CredentialRef::new(name).ok()?;
        return credentials.resolve_now(&reference).map(|found| found.value);
    }
    std::env::var(name).ok()
}
