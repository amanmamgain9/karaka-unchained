//! What the seam speaks: search and fetch requests and results, and the
//! two provider traits. (dsh: `web/src/types.ts`.)

use std::future::Future;
use std::pin::Pin;

use karaka_fs::AbortSignal;

use crate::error::WebError;

/// What one search backend is asked to search: one query. A caller may
/// send several requests. (dsh: `WebSearchRequest`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebSearchRequest {
    pub query: String,
    /// The most sources to return; the seam cuts the result down to it.
    /// `None` means no limit. The `web_search` tool always sets it. A
    /// provider whose API takes a result count, such as Exa's
    /// `numResults`, should send it to save cost and time, but the seam
    /// enforces the limit either way.
    pub max_results: Option<usize>,
}

impl WebSearchRequest {
    /// A request for `query`, with no limit.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            max_results: None,
        }
    }

    /// The same request, returning at most `max_results` sources.
    #[must_use]
    pub fn with_max_results(mut self, max_results: usize) -> Self {
        self.max_results = Some(max_results);
        self
    }
}

/// What a search found. (dsh: `WebSearchResult`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebSearchResult {
    /// An answer or summary the provider wrote itself, if it writes one:
    /// Perplexity does; Exa and DeepSeek don't.
    pub content: Option<String>,
    /// The sources to cite, already cut to the request's `max_results`.
    pub sources: Vec<WebSearchSource>,
    /// True when the seam dropped sources to honour `max_results`.
    pub truncated: bool,
}

/// One source to cite. Only the URL is certain: not every provider gives
/// a title, a snippet or a date, and making them up would have the seam
/// lie. The `web_search` tool shows the title, or the URL's host without
/// one. (dsh: `WebSearchSource`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebSearchSource {
    pub url: String,
    pub title: Option<String>,
    pub snippet: Option<String>,
    /// When it was published or crawled, as the provider wrote it
    /// (ISO 8601).
    pub published_at: Option<String>,
}

impl WebSearchSource {
    /// A source with only its URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }
}

/// What one fetch backend is asked to retrieve. It has no timeout,
/// format, prompt or extraction settings on purpose: the cancel is passed
/// beside it, and presentation belongs to the tool. (dsh:
/// `WebFetchRequest`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebFetchRequest {
    pub url: String,
}

impl WebFetchRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }
}

/// What a fetch retrieved. A response that isn't a 2xx is a result, not
/// an error: its status is part of what was fetched. [`WebError`] is for
/// failing to retrieve or represent the resource safely. (dsh:
/// `WebFetchResult`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebFetchResult {
    /// The URL after any redirects the provider allowed. The requested
    /// one is in the request.
    pub url: String,
    pub status_code: u16,
    /// The decoded body, by kind.
    pub body: WebFetchBody,
    /// True when the provider cut the decoded body short.
    pub truncated: bool,
}

/// A fetched body, by kind. The set is closed: the provider decodes the
/// kind and the tool renders it, so a new kind is a change to both, which
/// Rust's exhaustive `match` enforces as dsh's `assertNever` does. (dsh:
/// `WebFetchBody`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebFetchBody {
    Html { content: String },
    Text { content: String },
}

impl WebFetchBody {
    /// The decoded text, whatever the kind.
    pub fn content(&self) -> &str {
        match self {
            Self::Html { content } | Self::Text { content } => content,
        }
    }
}

/// What a provider's `search` resolves to.
pub type SearchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WebSearchResult, WebError>> + Send + 'a>>;

/// What a provider's `fetch` resolves to.
pub type FetchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WebFetchResult, WebError>> + Send + 'a>>;

/// A search backend, registered with
/// [`WebRuntime::register_search_provider`](crate::WebRuntime::register_search_provider).
/// (dsh: `WebSearchProvider`.)
pub trait WebSearchProvider: Send + Sync {
    /// Stable, and unique among search providers.
    fn id(&self) -> &str;

    /// Whether it can run now. A cheap local check, with no network call.
    fn available(&self) -> bool;

    /// Runs one search, ending promptly with `WEB_ABORTED` when `signal`
    /// fires.
    fn search<'a>(
        &'a self,
        request: &'a WebSearchRequest,
        signal: Option<&'a AbortSignal>,
    ) -> SearchFuture<'a>;
}

/// A fetch backend, registered with
/// [`WebRuntime::register_fetch_provider`](crate::WebRuntime::register_fetch_provider).
/// (dsh: `WebFetchProvider`.)
pub trait WebFetchProvider: Send + Sync {
    /// Stable, and unique among fetch providers.
    fn id(&self) -> &str;

    /// Whether it can run now. A cheap local check, with no network call.
    fn available(&self) -> bool;

    /// Retrieves one URL, ending promptly with `WEB_ABORTED` when
    /// `signal` fires.
    fn fetch<'a>(
        &'a self,
        request: &'a WebFetchRequest,
        signal: Option<&'a AbortSignal>,
    ) -> FetchFuture<'a>;
}
