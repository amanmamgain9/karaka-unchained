//! [`WebSearchDeepSeekPlugin`], which registers the DeepSeek search
//! provider in the web seam, and its config. (dsh:
//! `web-search-deepseek/src/index.ts`, `apply` and `Config`.)
//!
//! The provider has its own endpoint: it doesn't use the chat model's
//! `DEEPSEEK_BASE_URL`. It resolves `DEEPSEEK_API_KEY`, or the reference
//! the config names, at each search, so a stored or rotated key needs no
//! restart.

use std::fmt;
use std::sync::Arc;

use karaka_credentials::{CredentialRef, Credentials, EnvLookup};
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_web::WebRuntime;
use serde_json::Value;

use crate::provider::{
    DEEPSEEK_DEFAULT_API_VERSION, DEEPSEEK_DEFAULT_BASE_URL, DEEPSEEK_DEFAULT_MAX_TOKENS,
    DEEPSEEK_DEFAULT_MAX_USES, DEEPSEEK_DEFAULT_MODEL, DeepSeekSearchProvider,
    DeepSeekSearchProviderOptions, KeyFuture, ResolveApiKey,
};

/// The search endpoint's variable, apart from the chat model's
/// `DEEPSEEK_BASE_URL`. (dsh: `SEARCH_BASE_URL_ENV`.)
pub const SEARCH_BASE_URL_ENV: &str = "DEEPSEEK_SEARCH_BASE_URL";

/// The credential reference when the config names none.
const DEFAULT_API_KEY_ENV: &str = "DEEPSEEK_API_KEY";

/// The config keys, in dsh's spelling.
const KEYS: [&str; 7] = [
    "apiKey",
    "apiKeyEnv",
    "baseURL",
    "model",
    "apiVersion",
    "maxTokens",
    "maxUses",
];

/// The `web-search-deepseek` row's config, every default filled in. (dsh:
/// `Config`.)
///
/// dsh's fields are volatile, read at each search. Karaka has no live
/// settings, so these are fixed when the runtime starts; the key is still
/// resolved at each search. (Karaka's own.)
#[derive(Clone, PartialEq, Eq)]
pub struct DeepSeekSearchConfig {
    /// A literal key. A reference is better: no secret in the config.
    pub api_key: Option<String>,
    /// The credential reference resolved at each search.
    /// `DEEPSEEK_API_KEY` by default.
    pub api_key_env: String,
    /// The endpoint's base; `/messages` is appended. Unset reads
    /// `DEEPSEEK_SEARCH_BASE_URL`, then DeepSeek's own.
    pub base_url: Option<String>,
    /// `deepseek-v4-flash` by default.
    pub model: String,
    /// `2023-06-01` by default.
    pub api_version: String,
    /// The Messages call's `max_tokens`; 4096 by default.
    pub max_tokens: u64,
    /// The most `web_search` uses in one call; 5 by default.
    pub max_uses: u64,
}

impl Default for DeepSeekSearchConfig {
    fn default() -> Self {
        Self {
            api_key: None,
            api_key_env: DEFAULT_API_KEY_ENV.into(),
            base_url: None,
            model: DEEPSEEK_DEFAULT_MODEL.into(),
            api_version: DEEPSEEK_DEFAULT_API_VERSION.into(),
            max_tokens: DEEPSEEK_DEFAULT_MAX_TOKENS,
            max_uses: DEEPSEEK_DEFAULT_MAX_USES,
        }
    }
}

// The key is a secret, so it's never printed.
impl fmt::Debug for DeepSeekSearchConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekSearchConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("api_key_env", &self.api_key_env)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_version", &self.api_version)
            .field("max_tokens", &self.max_tokens)
            .field("max_uses", &self.max_uses)
            .finish()
    }
}

/// Reads the row's config as dsh's row writes it, camelCase, filling in
/// dsh's defaults. `maxTokens` and `maxUses` must be whole numbers of at
/// least 1, and `apiKeyEnv` a credential reference.
///
/// # Errors
///
/// An unknown key, a value of the wrong kind, or one dsh's schema would
/// refuse. (Karaka's own: dsh's schema drops an unknown key, and checks
/// the reference at each search; Karaka's rows refuse both when they
/// load, as the other rows do.)
pub fn resolve_config(config: &Value) -> Result<DeepSeekSearchConfig, String> {
    let Value::Object(map) = config else {
        return Err("web-search-deepseek: config must be an object".into());
    };
    if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!(
            "web-search-deepseek: unknown key \"{key}\" (allowed: {})",
            KEYS.join(", ")
        ));
    }
    let string = |key: &str| match map.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(format!(
            "web-search-deepseek: {key} ({other}) must be a string"
        )),
    };
    let count = |key: &str| match map.get(key) {
        None => Ok(None),
        Some(value) => match value.as_u64().filter(|count| *count >= 1) {
            Some(count) => Ok(Some(count)),
            None => Err(format!(
                "web-search-deepseek: {key} ({value}) must be a whole number of at least 1"
            )),
        },
    };
    let defaults = DeepSeekSearchConfig::default();
    let resolved = DeepSeekSearchConfig {
        api_key: string("apiKey")?,
        api_key_env: string("apiKeyEnv")?.unwrap_or(defaults.api_key_env),
        base_url: string("baseURL")?,
        model: string("model")?.unwrap_or(defaults.model),
        api_version: string("apiVersion")?.unwrap_or(defaults.api_version),
        max_tokens: count("maxTokens")?.unwrap_or(defaults.max_tokens),
        max_uses: count("maxUses")?.unwrap_or(defaults.max_uses),
    };
    CredentialRef::new(&resolved.api_key_env)
        .map_err(|error| format!("web-search-deepseek: apiKeyEnv: {error}"))?;
    Ok(resolved)
}

/// Registers the DeepSeek search provider in the [`WebRuntime`]. (dsh:
/// `apply`.)
///
/// dsh's provider also asks the DeepSeek account service for a token when
/// the asking session runs on the `deepseek-account` route, and records
/// each request on that session. Karaka has neither an account route nor
/// a current initiator, so it does neither. (Karaka's own.)
pub struct WebSearchDeepSeekPlugin {
    config: DeepSeekSearchConfig,
    credentials: bool,
    lookup: Option<EnvLookup>,
}

impl WebSearchDeepSeekPlugin {
    /// The provider, resolving its key from the process environment.
    pub fn new(config: DeepSeekSearchConfig) -> Self {
        Self {
            config,
            credentials: false,
            lookup: None,
        }
    }

    /// Resolves the key through the [`Credentials`] port instead, as dsh
    /// does when `ctx.credentials` is mounted. The plugin then requires
    /// it: Karaka's kernel has no optional ports, so whoever mounts both
    /// says so.
    #[must_use]
    pub fn with_credentials(mut self) -> Self {
        self.credentials = true;
        self
    }

    /// Reads the environment through `lookup` instead; for tests.
    #[must_use]
    pub fn with_lookup(mut self, lookup: EnvLookup) -> Self {
        self.lookup = Some(lookup);
        self
    }
}

impl fmt::Debug for WebSearchDeepSeekPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSearchDeepSeekPlugin")
            .field("config", &self.config)
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

impl Plugin for WebSearchDeepSeekPlugin {
    /// (dsh: `name`.)
    fn name(&self) -> &str {
        "web-search-deepseek"
    }

    /// (dsh: `inject: ['web']`, and `ctx.get('credentials')`.)
    fn requires(&self) -> Vec<PortId> {
        let mut ports = vec![PortId::of::<WebRuntime>()];
        if self.credentials {
            ports.push(PortId::of::<dyn Credentials>());
        }
        ports
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let reference = CredentialRef::new(&self.config.api_key_env)?;
        // Karaka has no launch-environment port: the binary copies the
        // `.env` layers into the process environment before anything
        // starts (`karaka/src/launch.rs`), so the process environment is
        // what dsh's `launchEnvironmentOf(ctx)` reads.
        let lookup: EnvLookup = self
            .lookup
            .clone()
            .unwrap_or_else(|| Arc::new(|name| std::env::var(name).ok()));
        let credentials = self.credentials.then(|| ctx.get::<dyn Credentials>());
        let resolve_api_key = key_resolver(reference.clone(), credentials, Arc::clone(&lookup));
        let config = self.config.clone();
        let provider = DeepSeekSearchProvider::new(move || DeepSeekSearchProviderOptions {
            api_key: config.api_key.clone().filter(|key| !key.is_empty()),
            resolve_api_key: Some(Arc::clone(&resolve_api_key)),
            api_key_env: Some(reference.clone()),
            base_url: base_url(&config, &*lookup),
            model: config.model.clone(),
            api_version: config.api_version.clone(),
            max_tokens: config.max_tokens,
            max_uses: config.max_uses,
            record_request: None,
        });
        // The plugin list is fixed for the runtime's life, so the provider
        // stays registered: dropping the registration keeps it.
        let _ = ctx
            .get::<WebRuntime>()
            .register_search_provider(Arc::new(provider))?;
        Ok(())
    }
}

/// The key for one search, through the credentials when they're mounted,
/// else the environment, where an empty value is none. (dsh:
/// `resolveApiKey` in `resolveOptions`.)
fn key_resolver(
    reference: CredentialRef,
    credentials: Option<Arc<dyn Credentials>>,
    lookup: EnvLookup,
) -> ResolveApiKey {
    Arc::new(move || -> KeyFuture {
        let reference = reference.clone();
        match &credentials {
            Some(credentials) => {
                let credentials = Arc::clone(credentials);
                Box::pin(async move {
                    Ok(credentials
                        .resolve(&reference)
                        .await?
                        .map(|resolved| resolved.value))
                })
            }
            None => {
                let key = lookup(reference.as_str()).filter(|value| !value.is_empty());
                Box::pin(async move { Ok(key) })
            }
        }
    })
}

/// The config's base URL, else `DEEPSEEK_SEARCH_BASE_URL`, else DeepSeek's.
/// An empty value counts, as dsh's `??` counts it.
fn base_url(config: &DeepSeekSearchConfig, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    config
        .base_url
        .clone()
        .or_else(|| lookup(SEARCH_BASE_URL_ENV))
        .unwrap_or_else(|| DEEPSEEK_DEFAULT_BASE_URL.into())
}

#[cfg(test)]
mod tests {
    use super::{DeepSeekSearchConfig, SEARCH_BASE_URL_ENV, base_url};
    use crate::DEEPSEEK_DEFAULT_BASE_URL;

    #[test]
    fn the_base_url_is_the_configs_then_the_environments_then_deepseeks() {
        let none = |_: &str| None;
        let set = |name: &str| (name == SEARCH_BASE_URL_ENV).then(|| "https://env.test/v1".into());
        let mut config = DeepSeekSearchConfig::default();
        assert_eq!(base_url(&config, &none), DEEPSEEK_DEFAULT_BASE_URL);
        assert_eq!(base_url(&config, &set), "https://env.test/v1");
        config.base_url = Some("https://config.test/v1".into());
        assert_eq!(base_url(&config, &set), "https://config.test/v1");
    }
}
