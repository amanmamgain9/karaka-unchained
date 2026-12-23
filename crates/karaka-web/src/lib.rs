//! Web access: the seam that search and fetch providers register into, and
//! that the web tools call. (dsh: `packages/web/web`, `dsh-web`.)
//!
//! Search and fetch share one seam, so provider selection, cancellation,
//! errors and configuration have one owner, while each keeps its own
//! request and result types. [`WebRuntime`] holds a registry for each, and
//! picks the provider when a search or fetch runs: the configured one, or
//! the only usable one. Which backends exist is the providers' business;
//! how the model sees the results is the tools'.
//!
//! - `types.rs`: requests, results, sources, fetched bodies, and the two
//!   provider traits.
//! - `error.rs`: [`WebError`] and dsh's string codes.
//! - `runtime.rs`: the registries, the selection rules, the `maxResults`
//!   cap, and the `web` row's config.
//! - `plugin.rs`: the plugin that provides the runtime.

mod error;
mod plugin;
mod runtime;
mod types;

pub use error::{
    Cause, WEB_ABORTED, WEB_BLOCKED_URL, WEB_DUPLICATE_PROVIDER, WEB_FETCH_TIMEOUT,
    WEB_FETCH_TOO_LARGE, WEB_INVALID_URL, WEB_PROVIDER_AMBIGUOUS, WEB_PROVIDER_CONFIGURED_MISSING,
    WEB_PROVIDER_CONFIGURED_UNAVAILABLE, WEB_PROVIDER_CREDENTIAL_MISSING, WEB_PROVIDER_ERROR,
    WEB_PROVIDER_UNAVAILABLE, WEB_REDIRECT_BLOCKED, WEB_UNSUPPORTED_CONTENT_TYPE, WebError,
};
pub use plugin::WebPlugin;
pub use runtime::{
    EnvLookup, FETCH_PROVIDER_ENV, ProviderRegistration, SEARCH_PROVIDER_ENV, WebConfig,
    WebRuntime, resolve_config,
};
pub use types::{
    FetchFuture, SearchFuture, WebFetchBody, WebFetchProvider, WebFetchRequest, WebFetchResult,
    WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};
