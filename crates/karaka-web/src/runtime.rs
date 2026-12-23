//! [`WebRuntime`]: the two registries, and the provider each search or
//! fetch runs on. (dsh: `WebRuntime` in `web/src/index.ts`.)
//!
//! # Selection
//!
//! The provider is picked when the search or fetch runs, never by the
//! order providers registered in:
//!
//! - a configured id that is registered and usable: that provider;
//! - a configured id that isn't registered: `WEB_PROVIDER_CONFIGURED_MISSING`;
//! - a configured id that is registered but unusable:
//!   `WEB_PROVIDER_CONFIGURED_UNAVAILABLE`;
//! - no id configured, exactly one usable provider: that one;
//! - no id configured, several usable: `WEB_PROVIDER_AMBIGUOUS`;
//! - no id configured, none usable: `WEB_PROVIDER_UNAVAILABLE`.
//!
//! The configured id is the config's, else `DSH_WEB_SEARCH_PROVIDER` or
//! `DSH_WEB_FETCH_PROVIDER` from the environment. The variables feed the
//! same setting as the config; they are not a separate rule.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use karaka_fs::AbortSignal;
use serde_json::Value;

use crate::error::{
    WEB_DUPLICATE_PROVIDER, WEB_PROVIDER_AMBIGUOUS, WEB_PROVIDER_CONFIGURED_MISSING,
    WEB_PROVIDER_CONFIGURED_UNAVAILABLE, WEB_PROVIDER_UNAVAILABLE, WebError,
};
use crate::types::{
    WebFetchProvider, WebFetchRequest, WebFetchResult, WebSearchProvider, WebSearchRequest,
    WebSearchResult,
};

/// The variable that names the search provider when the config doesn't.
pub const SEARCH_PROVIDER_ENV: &str = "DSH_WEB_SEARCH_PROVIDER";

/// The variable that names the fetch provider when the config doesn't.
pub const FETCH_PROVIDER_ENV: &str = "DSH_WEB_FETCH_PROVIDER";

/// Looks one environment variable up.
pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The `web` row's config: which provider each capability runs on. Unset
/// picks the only usable provider. (dsh: `WebRuntimeConfig`.)
///
/// dsh's fields are volatile: a saved setting applies to the next search
/// without remounting. Karaka has no live settings, so these are fixed
/// when the runtime starts. (Karaka's own.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebConfig {
    pub search_provider: Option<String>,
    pub fetch_provider: Option<String>,
}

/// Reads the `web` row's config as dsh's row writes it: an object with
/// `searchProvider` and `fetchProvider`, both strings and both optional.
/// (dsh: `WebRuntime.Config`.)
///
/// # Errors
///
/// An unknown key, or a value that isn't a string. (Karaka's own: dsh's
/// schema drops an unknown key; Karaka's rows refuse one, as the other
/// rows do.)
pub fn resolve_config(config: &Value) -> Result<WebConfig, String> {
    let Value::Object(map) = config else {
        return Err("web: config must be an object".into());
    };
    if let Some(key) = map
        .keys()
        .find(|key| !["searchProvider", "fetchProvider"].contains(&key.as_str()))
    {
        return Err(format!(
            "web: unknown key \"{key}\" (allowed: searchProvider, fetchProvider)"
        ));
    }
    let string = |key: &str| match map.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(format!("web: {key} ({other}) must be a string")),
    };
    Ok(WebConfig {
        search_provider: string("searchProvider")?,
        fetch_provider: string("fetchProvider")?,
    })
}

/// The web seam. (dsh: `ctx.web`.)
pub struct WebRuntime {
    shared: Arc<Shared>,
    config: WebConfig,
    search_provider_env: Option<String>,
    fetch_provider_env: Option<String>,
}

impl std::fmt::Debug for WebRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let registries = self.shared.lock();
        f.debug_struct("WebRuntime")
            .field("config", &self.config)
            .field(
                "search_providers",
                &registries.search.iter().map(|e| &e.id).collect::<Vec<_>>(),
            )
            .field(
                "fetch_providers",
                &registries.fetch.iter().map(|e| &e.id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl WebRuntime {
    /// An empty seam, reading the two variables from the process
    /// environment once, now, as dsh reads them when the service is made.
    ///
    /// Karaka has no launch-environment port: the binary copies the
    /// `.env` layers into the process environment before anything starts
    /// (`karaka/src/launch.rs`), so the process environment is the launch
    /// environment. Both variables start with `DSH_`, which no `.env`
    /// may set anyway.
    pub fn new(config: WebConfig) -> Self {
        Self::with_lookup(config, Arc::new(|name| std::env::var(name).ok()))
    }

    /// As [`new`](Self::new), reading the environment through `lookup`.
    pub fn with_lookup(config: WebConfig, lookup: EnvLookup) -> Self {
        Self {
            shared: Arc::default(),
            config,
            search_provider_env: lookup(SEARCH_PROVIDER_ENV),
            fetch_provider_env: lookup(FETCH_PROVIDER_ENV),
        }
    }

    /// Adds a search provider under its id.
    ///
    /// dsh also removes it when the registering plugin is disposed; a
    /// Karaka runtime's plugins are never disposed, so only
    /// [`ProviderRegistration::remove`] takes it out.
    ///
    /// # Errors
    ///
    /// `WEB_DUPLICATE_PROVIDER` when a search provider already has its id.
    pub fn register_search_provider(
        &self,
        provider: Arc<dyn WebSearchProvider>,
    ) -> Result<ProviderRegistration, WebError> {
        let id = provider.id().to_owned();
        register(&mut self.shared.lock().search, id.clone(), provider)?;
        Ok(ProviderRegistration {
            shared: Arc::downgrade(&self.shared),
            kind: Kind::Search,
            id,
        })
    }

    /// Adds a fetch provider under its id. Fetch ids are separate from
    /// search ids, so one backend may register both under one id.
    ///
    /// # Errors
    ///
    /// `WEB_DUPLICATE_PROVIDER` when a fetch provider already has its id.
    pub fn register_fetch_provider(
        &self,
        provider: Arc<dyn WebFetchProvider>,
    ) -> Result<ProviderRegistration, WebError> {
        let id = provider.id().to_owned();
        register(&mut self.shared.lock().fetch, id.clone(), provider)?;
        Ok(ProviderRegistration {
            shared: Arc::downgrade(&self.shared),
            kind: Kind::Fetch,
            id,
        })
    }

    /// Runs one search on the selected provider, passing `signal` on, and
    /// cuts its sources to `request.max_results`, setting `truncated` when
    /// it drops any.
    ///
    /// # Errors
    ///
    /// A selection error (see the module's rules), or the provider's.
    pub async fn search(
        &self,
        request: &WebSearchRequest,
        signal: Option<&AbortSignal>,
    ) -> Result<WebSearchResult, WebError> {
        let configured = self
            .config
            .search_provider
            .as_deref()
            .or(self.search_provider_env.as_deref());
        let provider = {
            let registries = self.shared.lock();
            resolve(&registries.search, configured, |p| p.available())?
        };
        let result = provider.search(request, signal).await?;
        Ok(cap_sources(result, request.max_results))
    }

    /// Retrieves one URL on the selected provider, passing `signal` on. A
    /// response that isn't a 2xx is a result.
    ///
    /// # Errors
    ///
    /// A selection error (see the module's rules), or the provider's.
    pub async fn fetch(
        &self,
        request: &WebFetchRequest,
        signal: Option<&AbortSignal>,
    ) -> Result<WebFetchResult, WebError> {
        let configured = self
            .config
            .fetch_provider
            .as_deref()
            .or(self.fetch_provider_env.as_deref());
        let provider = {
            let registries = self.shared.lock();
            resolve(&registries.fetch, configured, |p| p.available())?
        };
        provider.fetch(request, signal).await
    }
}

/// A provider in the seam, which [`remove`](Self::remove) takes out.
/// Dropping it leaves the provider in.
#[must_use = "dropping a registration keeps the provider; call `remove` to take it out"]
pub struct ProviderRegistration {
    shared: Weak<Shared>,
    kind: Kind,
    id: String,
}

impl ProviderRegistration {
    /// Takes the provider out. (dsh: the registration's disposer.)
    pub fn remove(self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let mut registries = shared.lock();
        match self.kind {
            Kind::Search => registries.search.retain(|entry| entry.id != self.id),
            Kind::Fetch => registries.fetch.retain(|entry| entry.id != self.id),
        }
    }
}

impl std::fmt::Debug for ProviderRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderRegistration")
            .field("kind", &self.kind)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Search,
    Fetch,
}

/// One registered provider. Its id is unique in its registry, and only
/// its own [`ProviderRegistration`] removes it, so the id alone names it.
struct Entry<P: ?Sized> {
    id: String,
    provider: Arc<P>,
}

/// The registries, in registration order, as dsh's `Map`s keep them.
#[derive(Default)]
struct Registries {
    search: Vec<Entry<dyn WebSearchProvider>>,
    fetch: Vec<Entry<dyn WebFetchProvider>>,
}

#[derive(Default)]
struct Shared {
    registries: Mutex<Registries>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Registries> {
        self.registries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Adds `provider` under `id`, refusing a taken id.
fn register<P: ?Sized>(
    store: &mut Vec<Entry<P>>,
    id: String,
    provider: Arc<P>,
) -> Result<(), WebError> {
    if store.iter().any(|entry| entry.id == id) {
        return Err(WebError::new(
            format!("a web provider with id \"{id}\" is already registered"),
            WEB_DUPLICATE_PROVIDER,
        ));
    }
    store.push(Entry { id, provider });
    Ok(())
}

/// The selected provider, or the error saying why none is. (dsh:
/// `resolveProvider`.)
fn resolve<P: ?Sized>(
    store: &[Entry<P>],
    configured: Option<&str>,
    available: impl Fn(&P) -> bool,
) -> Result<Arc<P>, WebError> {
    if let Some(id) = configured {
        let Some(entry) = store.iter().find(|entry| entry.id == id) else {
            return Err(WebError::new(
                format!("configured web provider \"{id}\" is not registered"),
                WEB_PROVIDER_CONFIGURED_MISSING,
            ));
        };
        if !available(&entry.provider) {
            return Err(WebError::new(
                format!("configured web provider \"{id}\" is registered but unavailable"),
                WEB_PROVIDER_CONFIGURED_UNAVAILABLE,
            ));
        }
        return Ok(Arc::clone(&entry.provider));
    }
    let usable: Vec<&Entry<P>> = store
        .iter()
        .filter(|entry| available(&entry.provider))
        .collect();
    match usable.as_slice() {
        [] => Err(WebError::new(
            "no usable web provider is registered",
            WEB_PROVIDER_UNAVAILABLE,
        )),
        [single] => Ok(Arc::clone(&single.provider)),
        several => {
            let ids: Vec<&str> = several.iter().map(|entry| entry.id.as_str()).collect();
            Err(WebError::new(
                format!(
                    "multiple usable web providers are registered ({}); configure one explicitly",
                    ids.join(", ")
                ),
                WEB_PROVIDER_AMBIGUOUS,
            ))
        }
    }
}

/// Cuts `sources` to `max_results`, and says so. (dsh: `capSources`.)
fn cap_sources(mut result: WebSearchResult, max_results: Option<usize>) -> WebSearchResult {
    if let Some(max) = max_results
        && result.sources.len() > max
    {
        result.sources.truncate(max);
        result.truncated = true;
    }
    result
}
