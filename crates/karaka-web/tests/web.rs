//! The web seam. Ported from dsh's `web/tests/web.spec.ts`.
//!
//! Not ported:
//! - "disposes provider registrations when the contributing fiber is
//!   disposed": a Karaka runtime's plugins are never disposed, so only a
//!   registration's `remove` takes a provider out (the first case);
//! - "live provider selection": Karaka has no live settings, so the
//!   config is fixed when the runtime starts.

use std::sync::{Arc, Mutex};

use karaka_fs::{AbortController, AbortSignal};
use karaka_kernel::Runtime;
use karaka_web::{
    FETCH_PROVIDER_ENV, FetchFuture, SEARCH_PROVIDER_ENV, SearchFuture, WEB_DUPLICATE_PROVIDER,
    WEB_INVALID_URL, WEB_PROVIDER_AMBIGUOUS, WEB_PROVIDER_CONFIGURED_MISSING,
    WEB_PROVIDER_CONFIGURED_UNAVAILABLE, WEB_PROVIDER_UNAVAILABLE, WebConfig, WebError,
    WebFetchBody, WebFetchProvider, WebFetchRequest, WebFetchResult, WebPlugin, WebRuntime,
    WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource, resolve_config,
};
use serde_json::json;

const AVAILABLE: bool = true;
const UNAVAILABLE: bool = false;

/// A scripted search provider: it answers with `result`, and records
/// whether each call had a signal and whether it had fired by the end.
struct SearchStub {
    id: String,
    available: bool,
    result: WebSearchResult,
    seen: Mutex<Vec<Option<AbortSignal>>>,
}

impl WebSearchProvider for SearchStub {
    fn id(&self) -> &str {
        &self.id
    }

    fn available(&self) -> bool {
        self.available
    }

    fn search<'a>(
        &'a self,
        _request: &'a WebSearchRequest,
        signal: Option<&'a AbortSignal>,
    ) -> SearchFuture<'a> {
        self.seen.lock().unwrap().push(signal.cloned());
        let result = self.result.clone();
        Box::pin(async move { Ok(result) })
    }
}

fn search_provider(id: &str, available: bool, result: WebSearchResult) -> Arc<SearchStub> {
    Arc::new(SearchStub {
        id: id.into(),
        available,
        result,
        seen: Mutex::default(),
    })
}

/// A provider answering with `content: marker` and no sources.
fn marked(id: &str, available: bool) -> Arc<SearchStub> {
    search_provider(id, available, search_result(id, Vec::new()))
}

fn search_result(marker: &str, sources: Vec<WebSearchSource>) -> WebSearchResult {
    WebSearchResult {
        content: Some(marker.into()),
        sources,
        truncated: false,
    }
}

struct FetchStub {
    id: String,
    available: bool,
    result: WebFetchResult,
}

impl WebFetchProvider for FetchStub {
    fn id(&self) -> &str {
        &self.id
    }

    fn available(&self) -> bool {
        self.available
    }

    fn fetch<'a>(
        &'a self,
        _request: &'a WebFetchRequest,
        _signal: Option<&'a AbortSignal>,
    ) -> FetchFuture<'a> {
        let result = self.result.clone();
        Box::pin(async move { Ok(result) })
    }
}

fn fetch_provider(id: &str, available: bool) -> Arc<FetchStub> {
    Arc::new(FetchStub {
        id: id.into(),
        available,
        result: WebFetchResult {
            url: "https://example.com".into(),
            status_code: 200,
            body: WebFetchBody::Text { content: id.into() },
            truncated: false,
        },
    })
}

/// A seam with `config` and an empty environment.
fn web(config: WebConfig) -> WebRuntime {
    WebRuntime::with_lookup(config, Arc::new(|_| None))
}

fn configured(search: &str) -> WebConfig {
    WebConfig {
        search_provider: Some(search.into()),
        fetch_provider: None,
    }
}

async fn search(web: &WebRuntime) -> Result<WebSearchResult, WebError> {
    web.search(&WebSearchRequest::new("q"), None).await
}

async fn search_code(web: &WebRuntime) -> String {
    search(web)
        .await
        .expect_err("the search fails")
        .code()
        .to_owned()
}

async fn search_content(web: &WebRuntime) -> String {
    search(web)
        .await
        .expect("the search runs")
        .content
        .expect("the stub writes content")
}

// WebRuntime registration

#[tokio::test]
async fn registers_a_search_provider_and_removes_it_through_its_registration() {
    let web = web(WebConfig::default());
    let registration = web
        .register_search_provider(marked("exa", AVAILABLE))
        .expect("registers");
    assert_eq!(search_content(&web).await, "exa");

    registration.remove();
    assert_eq!(search_code(&web).await, WEB_PROVIDER_UNAVAILABLE);
}

#[tokio::test]
async fn refuses_a_duplicate_search_id() {
    let web = web(WebConfig::default());
    let _ = web
        .register_search_provider(marked("exa", AVAILABLE))
        .expect("registers");
    let error = web
        .register_search_provider(marked("exa", AVAILABLE))
        .expect_err("refused");
    assert_eq!(error.code(), WEB_DUPLICATE_PROVIDER);
    assert_eq!(
        error.message(),
        "a web provider with id \"exa\" is already registered"
    );
}

#[tokio::test]
async fn search_and_fetch_ids_are_separate() {
    let web = web(WebConfig::default());
    let _ = web
        .register_search_provider(marked("shared", AVAILABLE))
        .expect("registers");
    let _ = web
        .register_fetch_provider(fetch_provider("shared", AVAILABLE))
        .expect("the same id registers for fetch");
}

// WebRuntime execution resolution

#[tokio::test]
async fn nothing_registered_is_unavailable() {
    let web = web(WebConfig::default());
    assert_eq!(search_code(&web).await, WEB_PROVIDER_UNAVAILABLE);
}

#[tokio::test]
async fn providers_none_usable_is_unavailable() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(marked("exa", UNAVAILABLE));
    assert_eq!(search_code(&web).await, WEB_PROVIDER_UNAVAILABLE);
}

#[tokio::test]
async fn an_unregistered_configured_id_is_missing() {
    let web = web(configured("perplexity"));
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let error = search(&web).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_CONFIGURED_MISSING);
    assert_eq!(
        error.message(),
        "configured web provider \"perplexity\" is not registered"
    );
}

#[tokio::test]
async fn an_unusable_configured_id_is_unavailable() {
    let web = web(configured("exa"));
    let _ = web.register_search_provider(marked("exa", UNAVAILABLE));
    assert_eq!(search_code(&web).await, WEB_PROVIDER_CONFIGURED_UNAVAILABLE);
}

#[tokio::test]
async fn two_usable_providers_are_ambiguous_rather_than_picked_by_order() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let _ = web.register_search_provider(marked("perplexity", AVAILABLE));
    let error = search(&web).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_AMBIGUOUS);
    assert_eq!(
        error.message(),
        "multiple usable web providers are registered (exa, perplexity); configure one explicitly"
    );
}

#[tokio::test]
async fn runs_the_configured_provider_beside_another_usable_one() {
    let web = web(configured("perplexity"));
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let _ = web.register_search_provider(marked("perplexity", AVAILABLE));
    assert_eq!(search_content(&web).await, "perplexity");
}

#[tokio::test]
async fn auto_selection_ignores_unusable_providers() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let _ = web.register_search_provider(marked("perplexity", UNAVAILABLE));
    assert_eq!(search_content(&web).await, "exa");
}

#[tokio::test]
async fn registration_order_does_not_change_auto_selection() {
    let a = web(WebConfig::default());
    let _ = a.register_search_provider(marked("exa", UNAVAILABLE));
    let _ = a.register_search_provider(marked("perplexity", AVAILABLE));
    assert_eq!(search_content(&a).await, "perplexity");

    let b = web(WebConfig::default());
    let _ = b.register_search_provider(marked("perplexity", AVAILABLE));
    let _ = b.register_search_provider(marked("exa", UNAVAILABLE));
    assert_eq!(search_content(&b).await, "perplexity");
}

#[tokio::test]
async fn runs_the_selected_provider_and_returns_its_result() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(search_provider(
        "exa",
        AVAILABLE,
        search_result("answer", vec![WebSearchSource::new("https://a")]),
    ));
    let result = search(&web).await.expect("runs");
    assert_eq!(result.content.as_deref(), Some("answer"));
    assert_eq!(result.sources, vec![WebSearchSource::new("https://a")]);
}

#[tokio::test]
async fn passes_the_abort_signal_to_the_provider() {
    let web = web(WebConfig::default());
    let provider = marked("exa", AVAILABLE);
    let _ = web.register_search_provider(provider.clone());
    let controller = AbortController::new();
    let signal = controller.signal();
    web.search(&WebSearchRequest::new("q"), Some(&signal))
        .await
        .expect("runs");

    let seen = provider.seen.lock().unwrap();
    let passed = seen[0].as_ref().expect("the provider got a signal");
    assert!(!passed.is_aborted());
    // The provider's signal is the caller's: it fires with it.
    controller.abort();
    assert!(passed.is_aborted());
}

// Karaka's own: the environment's fallbacks.

#[tokio::test]
async fn the_environment_names_the_search_provider_when_the_config_does_not() {
    let web = WebRuntime::with_lookup(
        WebConfig::default(),
        Arc::new(|name| (name == SEARCH_PROVIDER_ENV).then(|| "perplexity".to_owned())),
    );
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let _ = web.register_search_provider(marked("perplexity", AVAILABLE));
    assert_eq!(search_content(&web).await, "perplexity");
}

#[tokio::test]
async fn the_config_wins_over_the_environment() {
    let web = WebRuntime::with_lookup(
        configured("exa"),
        Arc::new(|name| (name == SEARCH_PROVIDER_ENV).then(|| "perplexity".to_owned())),
    );
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let _ = web.register_search_provider(marked("perplexity", AVAILABLE));
    assert_eq!(search_content(&web).await, "exa");
}

#[tokio::test]
async fn the_environment_names_the_fetch_provider_when_the_config_does_not() {
    let web = WebRuntime::with_lookup(
        WebConfig::default(),
        Arc::new(|name| (name == FETCH_PROVIDER_ENV).then(|| "missing".to_owned())),
    );
    let _ = web.register_fetch_provider(fetch_provider("http", AVAILABLE));
    let error = web
        .fetch(&WebFetchRequest::new("https://example.com"), None)
        .await
        .expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_CONFIGURED_MISSING);
    // The search variable doesn't name a fetch provider.
    let web = WebRuntime::with_lookup(
        WebConfig::default(),
        Arc::new(|name| (name == SEARCH_PROVIDER_ENV).then(|| "missing".to_owned())),
    );
    let _ = web.register_fetch_provider(fetch_provider("http", AVAILABLE));
    web.fetch(&WebFetchRequest::new("https://example.com"), None)
        .await
        .expect("runs");
}

// WebRuntime maxResults enforcement

fn three_sources() -> Vec<WebSearchSource> {
    ["https://1", "https://2", "https://3"]
        .into_iter()
        .map(WebSearchSource::new)
        .collect()
}

#[tokio::test]
async fn cuts_sources_and_sets_truncated_when_a_provider_returns_too_many() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(search_provider(
        "exa",
        AVAILABLE,
        search_result("exa", three_sources()),
    ));
    let result = web
        .search(&WebSearchRequest::new("q").with_max_results(2), None)
        .await
        .expect("runs");
    assert_eq!(result.sources.len(), 2);
    assert!(result.truncated);
}

#[tokio::test]
async fn leaves_truncated_false_within_the_limit() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(search_provider(
        "exa",
        AVAILABLE,
        search_result("exa", vec![WebSearchSource::new("https://1")]),
    ));
    let result = web
        .search(&WebSearchRequest::new("q").with_max_results(8), None)
        .await
        .expect("runs");
    assert_eq!(result.sources.len(), 1);
    assert!(!result.truncated);
}

#[tokio::test]
async fn no_limit_without_max_results() {
    let web = web(WebConfig::default());
    let mut sources = three_sources();
    sources.pop();
    let _ = web.register_search_provider(search_provider(
        "exa",
        AVAILABLE,
        search_result("exa", sources),
    ));
    let result = search(&web).await.expect("runs");
    assert_eq!(result.sources.len(), 2);
    assert!(!result.truncated);
}

// WebRuntime fetch capability

#[tokio::test]
async fn fetch_selects_and_runs_its_own_provider() {
    let web = web(WebConfig::default());
    let _ = web.register_fetch_provider(fetch_provider("http", AVAILABLE));
    let result = web
        .fetch(&WebFetchRequest::new("https://example.com"), None)
        .await
        .expect("runs");
    assert_eq!(result.body.content(), "http");
    assert_eq!(result.status_code, 200);
}

#[tokio::test]
async fn fetch_is_unavailable_with_only_a_search_provider() {
    let web = web(WebConfig::default());
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    let error = web
        .fetch(&WebFetchRequest::new("https://example.com"), None)
        .await
        .expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_UNAVAILABLE);
}

// WebError

#[test]
fn a_web_error_carries_its_code() {
    let error = WebError::new("boom", WEB_INVALID_URL);
    assert_eq!(error.code(), "WEB_INVALID_URL");
    assert_eq!(error.to_string(), "boom");
    assert_eq!(WebError::NAME, "WebError");
}

// Karaka's own: the row's config, and the plugin.

#[test]
fn the_config_reads_both_ids_and_refuses_what_dsh_would_not_write() {
    assert_eq!(resolve_config(&json!({})), Ok(WebConfig::default()));
    assert_eq!(
        resolve_config(&json!({ "searchProvider": "deepseek-official", "fetchProvider": "http" })),
        Ok(WebConfig {
            search_provider: Some("deepseek-official".into()),
            fetch_provider: Some("http".into()),
        })
    );
    assert_eq!(
        resolve_config(&json!({ "searchProvder": "x" })),
        Err("web: unknown key \"searchProvder\" (allowed: searchProvider, fetchProvider)".into())
    );
    assert_eq!(
        resolve_config(&json!({ "searchProvider": 1 })),
        Err("web: searchProvider (1) must be a string".into())
    );
    assert_eq!(
        resolve_config(&json!([])),
        Err("web: config must be an object".into())
    );
}

#[tokio::test]
async fn the_plugin_provides_the_seam() {
    let runtime = Runtime::start(vec![Box::new(
        WebPlugin::new(configured("exa")).with_lookup(Arc::new(|_| None)),
    )])
    .await
    .expect("starts");
    let web = runtime.get::<WebRuntime>();
    let _ = web.register_search_provider(marked("exa", AVAILABLE));
    assert_eq!(search_content(&web).await, "exa");
}

/// The seam's search future can cross threads, as a tool's must.
#[test]
fn a_search_is_send() {
    fn assert_send<T: Send>(_: T) {}
    let web = web(WebConfig::default());
    let request = WebSearchRequest::new("q");
    assert_send(web.search(&request, None));
}
