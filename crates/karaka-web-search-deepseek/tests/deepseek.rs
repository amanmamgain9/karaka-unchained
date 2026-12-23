//! The DeepSeek search provider and its plugin, against fake servers on
//! localhost. Ported from dsh's `web-search-deepseek/tests/deepseek.spec.ts`.
//!
//! Not ported:
//! - every case about the DeepSeek account route ("account
//!   authentication", "account route selection", "is available with only
//!   an account token resolver"): Karaka has no account route. The
//!   cancellation cases among them are covered for the key resolver;
//! - "is misconfigured when request limits are not positive integers",
//!   its fractional case, and "maps a synchronous resolver throw": Rust's
//!   types rule out a fractional limit and a resolver that throws;
//! - "maps an abort to WEB_ABORTED" with `fetch` failing on an
//!   `AbortError` of its own: reqwest has no such error, so only the
//!   caller's signal aborts (the custom-reason case);
//! - "has no default export", "survives the real Loader unwrapExports
//!   path" and "boots over ctx.web through the unwrapped module": they
//!   test Cordis's module loading;
//! - the plugin's disposal half of "registers the provider into ctx.web":
//!   a Karaka runtime's plugins are never disposed.
//!
//! Also not ported: `settings.spec.ts` (Karaka has no live settings) and
//! `egress.spec.ts` (dsh's `dsh-http-proxy` has no Karaka counterpart).

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use karaka_credentials::ResolvedCredential;
use karaka_credentials::{CredentialFuture, CredentialRef, Credentials, CredentialsPlugin};
use karaka_fs::{AbortController, AbortSignal};
use karaka_kernel::Runtime;
use karaka_web::{
    WEB_ABORTED, WEB_PROVIDER_CONFIGURED_MISSING, WEB_PROVIDER_CREDENTIAL_MISSING,
    WEB_PROVIDER_ERROR, WebConfig, WebError, WebPlugin, WebRuntime, WebSearchProvider,
    WebSearchRequest, WebSearchResult, WebSearchSource,
};
use karaka_web_search_deepseek::{
    AnthropicResponse, ContentBlock, DEEPSEEK_PROVIDER_ID, DeepSeekSearchConfig,
    DeepSeekSearchLlmRequest, DeepSeekSearchProvider, DeepSeekSearchProviderOptions, KeyFuture,
    ResolveApiKey, WebSearchDeepSeekPlugin, citation_snippets, map_anthropic_response,
    resolve_config,
};
use serde_json::{Value, json};
use support::{FakeServer, Reply, http_response, json_response, partial_response};
use tokio::net::TcpListener;
use tokio::sync::Notify;

/// The settings dsh's tests use, against `base_url`.
fn options(base_url: String) -> DeepSeekSearchProviderOptions {
    DeepSeekSearchProviderOptions {
        api_key: Some("ds-key".into()),
        base_url,
        model: "deepseek-chat".into(),
        api_version: "2023-06-01".into(),
        max_tokens: 4096,
        max_uses: 5,
        ..DeepSeekSearchProviderOptions::new()
    }
}

/// A response with one result block, and a text block carrying a snippet.
fn search_response() -> Value {
    json!({
        "content": [
            {
                "type": "text",
                "text": "Here is what I found.",
                "citations": [{ "type": "web_search_result_location", "url": "https://a.test", "cited_text": "excerpt for A" }],
            },
            {
                "type": "web_search_tool_result",
                "content": [
                    { "type": "web_search_result", "url": "https://a.test", "title": "A", "page_age": "2026-02-02" },
                    { "type": "web_search_result", "url": "https://b.test", "title": "B" },
                ],
            },
        ],
    })
}

/// A server answering every request with [`search_response`].
async fn search_server() -> FakeServer {
    FakeServer::always(json_response("200 OK", &search_response())).await
}

fn response(value: Value) -> AnthropicResponse {
    serde_json::from_value(value).expect("a response")
}

fn source(url: &str, title: Option<&str>, snippet: Option<&str>) -> WebSearchSource {
    WebSearchSource {
        url: url.into(),
        title: title.map(Into::into),
        snippet: snippet.map(Into::into),
        published_at: None,
    }
}

async fn search(
    provider: &DeepSeekSearchProvider,
    signal: Option<&AbortSignal>,
) -> Result<WebSearchResult, WebError> {
    provider.search(&WebSearchRequest::new("q"), signal).await
}

/// A resolver that counts its calls and resolves to `key`.
fn resolver(key: Result<Option<&str>, &str>, calls: &Arc<AtomicUsize>) -> ResolveApiKey {
    let key = key.map(|key| key.map(str::to_owned)).map_err(str::to_owned);
    let calls = Arc::clone(calls);
    Arc::new(move || -> KeyFuture {
        calls.fetch_add(1, Ordering::SeqCst);
        let key = key.clone();
        Box::pin(async move { key })
    })
}

/// A resolver that never resolves.
fn pending_resolver(calls: &Arc<AtomicUsize>, started: &Arc<Notify>) -> ResolveApiKey {
    let (calls, started) = (Arc::clone(calls), Arc::clone(started));
    Arc::new(move || -> KeyFuture {
        calls.fetch_add(1, Ordering::SeqCst);
        started.notify_one();
        Box::pin(std::future::pending())
    })
}

/// Waits until `server` has read a request.
async fn until_received(server: &FakeServer) {
    while server.received().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The endpoint guidance dsh appends to a failure after dispatch.
fn endpoint_guidance(endpoint: &str) -> String {
    format!(
        "\n\nThe web request used endpoint \"{endpoint}\". \
         Search endpoint configuration is separate from chat. If that endpoint is not intended, \
         guide the user to Plugins > Built-in plugin settings > Web search, where they can \
         change and save Messages API base URL. If that settings page is unavailable, the user can set \
         web-search-deepseek.baseURL to a trusted DeepSeek endpoint. Only the user should choose or change the endpoint."
    )
}

// citationSnippets

#[test]
fn citation_snippets_map_url_to_cited_text_first_wins() {
    let blocks: Vec<ContentBlock> = serde_json::from_value(json!([
        { "type": "text", "citations": [{ "url": "https://a.test", "cited_text": "first" }, { "url": "https://a.test", "cited_text": "second" }] },
        { "type": "text", "citations": [{ "url": "https://b.test", "cited_text": "b text" }] },
    ]))
    .expect("blocks");
    let map = citation_snippets(&blocks);
    assert_eq!(map.get("https://a.test").map(String::as_str), Some("first"));
    assert_eq!(
        map.get("https://b.test").map(String::as_str),
        Some("b text")
    );
}

#[test]
fn citation_snippets_ignore_citations_missing_url_or_text() {
    let blocks: Vec<ContentBlock> = serde_json::from_value(json!([
        { "type": "text", "citations": [{ "url": "https://a.test" }, { "cited_text": "orphan" }, { "url": "", "cited_text": "empty url" }] },
    ]))
    .expect("blocks");
    assert!(citation_snippets(&blocks).is_empty());
}

// mapAnthropicResponse

#[test]
fn mapping_joins_snippets_and_maps_page_age_to_published_at() {
    let result = map_anthropic_response(&response(search_response())).expect("maps");
    assert_eq!(
        result,
        WebSearchResult {
            content: None,
            sources: vec![
                WebSearchSource {
                    published_at: Some("2026-02-02".into()),
                    ..source("https://a.test", Some("A"), Some("excerpt for A"))
                },
                source("https://b.test", Some("B"), None),
            ],
            truncated: false,
        }
    );
}

#[test]
fn mapping_dedupes_urls_across_result_blocks_first_wins() {
    let result = map_anthropic_response(&response(json!({
        "content": [
            { "type": "web_search_tool_result", "content": [{ "type": "web_search_result", "url": "https://a.test", "title": "first" }] },
            { "type": "web_search_tool_result", "content": [{ "type": "web_search_result", "url": "https://a.test", "title": "second" }] },
        ],
    })))
    .expect("maps");
    assert_eq!(
        result.sources,
        vec![source("https://a.test", Some("first"), None)]
    );
}

#[test]
fn mapping_skips_other_items_and_empty_urls() {
    let result = map_anthropic_response(&response(json!({
        "content": [{
            "type": "web_search_tool_result",
            "content": [
                { "type": "web_search_result_error", "url": "https://err.test" },
                { "type": "web_search_result", "url": "" },
                { "type": "web_search_result", "url": "https://ok.test" },
            ],
        }],
    })))
    .expect("maps");
    assert_eq!(
        result.sources,
        vec![WebSearchSource::new("https://ok.test")]
    );
}

#[test]
fn mapping_leaves_out_absent_or_empty_fields() {
    let result = map_anthropic_response(&response(json!({
        "content": [{ "type": "web_search_tool_result", "content": [{ "type": "web_search_result", "url": "https://a.test", "title": "", "page_age": "" }] }],
    })))
    .expect("maps");
    assert_eq!(result.sources, vec![WebSearchSource::new("https://a.test")]);
}

#[test]
fn mapping_tolerates_a_text_block_without_citations() {
    let result = map_anthropic_response(&response(json!({
        "content": [
            { "type": "text", "text": "no citations here" },
            { "type": "web_search_tool_result", "content": [{ "type": "web_search_result", "url": "https://a.test", "title": "A" }] },
        ],
    })))
    .expect("maps");
    assert_eq!(
        result.sources,
        vec![source("https://a.test", Some("A"), None)]
    );
}

#[test]
fn mapping_tolerates_a_result_block_without_content() {
    let result = map_anthropic_response(&response(json!({
        "content": [
            { "type": "web_search_tool_result" },
            { "type": "web_search_tool_result", "content": [{ "type": "web_search_result", "url": "https://a.test" }] },
        ],
    })))
    .expect("maps");
    assert_eq!(result.sources, vec![WebSearchSource::new("https://a.test")]);
}

#[test]
fn mapping_fails_without_a_result_block() {
    let error = map_anthropic_response(&response(
        json!({ "content": [{ "type": "text", "text": "just prose, no search" }] }),
    ))
    .expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
}

#[test]
fn mapping_fails_without_content() {
    let error = map_anthropic_response(&response(json!({}))).expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
}

// DeepSeekSearchProvider availability

#[test]
fn unavailable_without_a_key() {
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: Some(String::new()),
        ..options("https://api.deepseek.test/anthropic/v1".into())
    });
    assert!(!provider.available());
}

#[test]
fn available_with_a_key() {
    let provider = DeepSeekSearchProvider::with_options(options(
        "https://api.deepseek.test/anthropic/v1".into(),
    ));
    assert!(provider.available());
}

#[test]
fn unavailable_with_a_base_url_that_does_not_parse() {
    let provider = DeepSeekSearchProvider::with_options(options("not a url".into()));
    assert!(!provider.available());
}

#[test]
fn unavailable_with_a_zero_limit() {
    let base = "https://api.deepseek.test/anthropic/v1".to_owned();
    let zero_tokens = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        max_tokens: 0,
        ..options(base.clone())
    });
    let zero_uses = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        max_uses: 0,
        ..options(base)
    });
    assert!(!zero_tokens.available());
    assert!(!zero_uses.available());
}

// DeepSeekSearchProvider request mapping

#[tokio::test]
async fn records_and_posts_the_same_messages_request_with_the_server_tool() {
    let server = Arc::new(search_server().await);
    let recorded: Arc<Mutex<Vec<(DeepSeekSearchLlmRequest, usize)>>> = Arc::default();
    let (log, watched) = (Arc::clone(&recorded), Arc::clone(&server));
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        record_request: Some(Arc::new(move |request| {
            // How many requests the server had when this one was recorded.
            log.lock()
                .unwrap()
                .push((request.clone(), watched.connections()));
        })),
        ..options(server.url("/anthropic/v1"))
    });
    provider
        .search(&WebSearchRequest::new("hello"), None)
        .await
        .expect("the search runs");

    let received = server.received();
    let sent = &received[0];
    assert_eq!(sent.line, "POST /anthropic/v1/messages HTTP/1.1");
    assert_eq!(sent.header("x-api-key"), Some("ds-key"));
    assert_eq!(sent.header("authorization"), Some("Bearer ds-key"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(sent.header("content-type"), Some("application/json"));
    assert_eq!(sent.header("accept"), Some("application/json"));
    // dsh's own user agent names dsh, so Karaka leaves it out, as
    // `karaka-anthropic` does.
    assert_eq!(sent.header("user-agent"), None);
    let body = json!({
        "model": "deepseek-chat",
        "max_tokens": 4096,
        "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Perform a web search for the query: hello" }] }],
        "tools": [{ "type": "web_search_20250305", "name": "web_search", "max_uses": 5 }],
        "thinking": { "type": "disabled" },
    });
    assert_eq!(sent.json(), body);

    let recorded = recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].0,
        DeepSeekSearchLlmRequest {
            endpoint: server.url("/anthropic/v1/messages"),
            api_version: "2023-06-01".into(),
            body,
        }
    );
    assert_eq!(recorded[0].1, 0, "recorded after the request was sent");
    assert_eq!(
        serde_json::to_value(&recorded[0].0).expect("serializes")["apiVersion"],
        "2023-06-01"
    );
}

/// dsh checks the signal reaches `fetch`; here, that a search under a
/// live signal runs, and that the signal firing mid-request ends it.
#[tokio::test]
async fn the_signal_reaches_the_request() {
    let server = search_server().await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let controller = AbortController::new();
    search(&provider, Some(&controller.signal()))
        .await
        .expect("the search runs");

    let hanging = FakeServer::start(|_| Reply::Hang).await;
    let provider = DeepSeekSearchProvider::with_options(options(hanging.url("/v1")));
    let controller = AbortController::new();
    let signal = controller.signal();
    let (result, ()) = tokio::join!(search(&provider, Some(&signal)), async {
        until_received(&hanging).await;
        controller.abort();
    });
    assert_eq!(result.expect_err("aborted").code(), WEB_ABORTED);
}

// DeepSeekSearchProvider settings changes mid-search

#[tokio::test]
async fn one_search_uses_one_set_of_settings_even_if_they_change_while_the_key_resolves() {
    let before_server = search_server().await;
    let after_server = search_server().await;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (on_start, on_release) = (Arc::clone(&started), Arc::clone(&release));
    let resolve: ResolveApiKey = Arc::new(move || -> KeyFuture {
        on_start.notify_one();
        let release = Arc::clone(&on_release);
        Box::pin(async move {
            release.notified().await;
            Ok(Some("key-from-before".to_owned()))
        })
    });
    let before = DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(Arc::clone(&resolve)),
        model: "model-before".into(),
        max_uses: 2,
        ..options(before_server.url("/v1"))
    };
    let after = DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(resolve),
        model: "model-after".into(),
        max_uses: 9,
        ..options(after_server.url("/v1"))
    };
    let current = Arc::new(Mutex::new(before));
    let read = Arc::clone(&current);
    let provider = DeepSeekSearchProvider::new(move || read.lock().unwrap().clone());

    let (result, ()) = tokio::join!(search(&provider, None), async {
        started.notified().await;
        *current.lock().unwrap() = after;
        release.notify_one();
    });
    result.expect("the search runs");

    // The key resolved for `before` never reaches `after`'s server.
    assert_eq!(after_server.connections(), 0);
    let sent = &before_server.received()[0];
    assert_eq!(sent.line, "POST /v1/messages HTTP/1.1");
    assert_eq!(sent.header("x-api-key"), Some("key-from-before"));
    assert_eq!(sent.json()["model"], "model-before");
}

// DeepSeekSearchProvider error handling

#[tokio::test]
async fn a_cancelled_search_resolves_no_key_records_nothing_and_sends_nothing() {
    let server = search_server().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let records = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&records);
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(resolver(Ok(Some("late-key")), &calls)),
        record_request: Some(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        })),
        ..options(server.url("/v1"))
    });
    let error = search(&provider, Some(&AbortSignal::aborted()))
        .await
        .expect_err("aborted");
    assert_eq!(error.code(), WEB_ABORTED);
    assert_eq!(error.message(), "DeepSeek search aborted");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(records.load(Ordering::SeqCst), 0);
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn a_cancel_ends_the_search_while_the_key_resolver_never_answers() {
    let server = search_server().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let records = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&records);
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(pending_resolver(&calls, &started)),
        record_request: Some(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        })),
        ..options(server.url("/v1"))
    });
    let controller = AbortController::new();
    let signal = controller.signal();
    let (result, ()) = tokio::join!(search(&provider, Some(&signal)), async {
        started.notified().await;
        controller.abort();
    });
    assert_eq!(result.expect_err("aborted").code(), WEB_ABORTED);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(records.load(Ordering::SeqCst), 0);
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn resolves_the_key_under_a_live_signal() {
    let server = search_server().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: Some(String::new()),
        resolve_api_key: Some(resolver(Ok(Some("resolved-key")), &calls)),
        ..options(server.url("/v1"))
    });
    let controller = AbortController::new();
    let result = search(&provider, Some(&controller.signal()))
        .await
        .expect("the search runs");
    assert!(!result.truncated);
    assert_eq!(
        server.received()[0].header("x-api-key"),
        Some("resolved-key")
    );
}

#[tokio::test]
async fn a_failing_key_resolver_is_a_provider_error() {
    let server = search_server().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(resolver(Err("credential backend failed"), &calls)),
        ..options(server.url("/v1"))
    });
    let controller = AbortController::new();
    let error = search(&provider, Some(&controller.signal()))
        .await
        .expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
    assert_eq!(
        error.message(),
        "DeepSeek search credential resolution failed: Error: credential backend failed"
    );
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn names_the_default_credential_reference_without_a_resolver() {
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: Some(String::new()),
        ..options("https://api.deepseek.test/anthropic/v1".into())
    });
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_CREDENTIAL_MISSING);
    assert!(
        error
            .message()
            .starts_with("DeepSeek search has no API key for \"DEEPSEEK_API_KEY\""),
        "{error}"
    );
}

#[tokio::test]
async fn sees_a_cancel_the_key_resolver_itself_fires() {
    let server = search_server().await;
    let controller = Arc::new(AbortController::new());
    let signal = controller.signal();
    let cancel = Arc::clone(&controller);
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: None,
        resolve_api_key: Some(Arc::new(move || -> KeyFuture {
            cancel.abort();
            Box::pin(async { Ok(Some("unused-key".to_owned())) })
        })),
        ..options(server.url("/v1"))
    });
    let error = search(&provider, Some(&signal)).await.expect_err("aborted");
    assert_eq!(error.code(), WEB_ABORTED);
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn an_http_error_is_a_provider_error_with_the_providers_message() {
    let server = FakeServer::always(json_response(
        "429 Too Many Requests",
        &json!({ "error": { "message": "rate limited" } }),
    ))
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/anthropic/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
    assert_eq!(
        error.message(),
        format!(
            "DeepSeek API error (HTTP 429): rate limited{}",
            endpoint_guidance(&server.url("/anthropic/v1/messages"))
        )
    );
}

#[tokio::test]
async fn reads_an_error_given_as_a_string() {
    let server = FakeServer::always(json_response(
        "400 Bad Request",
        &json!({ "error": "bad request" }),
    ))
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert!(
        error
            .message()
            .starts_with("DeepSeek API error (HTTP 400): bad request\n\n"),
        "{error}"
    );
}

#[tokio::test]
async fn keeps_the_status_line_when_the_error_body_is_not_json() {
    let server = FakeServer::always(http_response(
        "503 Service Unavailable",
        &[],
        "upstream error",
    ))
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert!(
        error
            .message()
            .starts_with("DeepSeek API error (HTTP 503)\n\n"),
        "{error}"
    );
}

#[tokio::test]
async fn keeps_the_status_line_when_the_json_error_has_no_detail() {
    let server = FakeServer::always(json_response("500 Internal Server Error", &json!({}))).await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert!(
        error
            .message()
            .starts_with("DeepSeek API error (HTTP 500)\n\n"),
        "{error}"
    );
}

#[tokio::test]
async fn a_cancel_while_the_request_waits_is_aborted() {
    let server = FakeServer::start(|_| Reply::Hang).await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let controller = AbortController::new();
    let signal = controller.signal();
    let (result, ()) = tokio::join!(search(&provider, Some(&signal)), async {
        until_received(&server).await;
        controller.abort();
    });
    assert_eq!(result.expect_err("aborted").code(), WEB_ABORTED);
}

#[tokio::test]
async fn a_success_body_that_is_not_json_is_a_provider_error() {
    let server = FakeServer::always(http_response("200 OK", &[], "not json")).await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
    assert!(
        error
            .message()
            .starts_with("DeepSeek returned an unprocessable response body: "),
        "{error}"
    );
}

#[tokio::test]
async fn a_success_body_of_the_wrong_shape_is_a_provider_error() {
    let server = FakeServer::always(json_response("200 OK", &json!({ "content": {} }))).await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
}

/// Karaka's own: a source with no URL, which dsh's code fails reading.
#[tokio::test]
async fn a_result_without_a_url_is_a_provider_error() {
    let server = FakeServer::always(json_response(
        "200 OK",
        &json!({ "content": [{ "type": "web_search_tool_result", "content": [{ "type": "web_search_result" }] }] }),
    ))
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
}

#[tokio::test]
async fn a_cancel_while_reading_the_success_body_is_aborted() {
    let server =
        FakeServer::start(|_| Reply::Stall(partial_response("200 OK", 1000, "{\"content\":")))
            .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let controller = AbortController::new();
    let signal = controller.signal();
    let (result, ()) = tokio::join!(search(&provider, Some(&signal)), async {
        until_received(&server).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        controller.abort();
    });
    assert_eq!(result.expect_err("aborted").code(), WEB_ABORTED);
}

#[tokio::test]
async fn a_cancel_while_reading_the_error_body_is_aborted() {
    let server = FakeServer::start(|_| {
        Reply::Stall(partial_response("500 Internal Server Error", 1000, "{"))
    })
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let controller = AbortController::new();
    let signal = controller.signal();
    let (result, ()) = tokio::join!(search(&provider, Some(&signal)), async {
        until_received(&server).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        controller.abort();
    });
    assert_eq!(result.expect_err("aborted").code(), WEB_ABORTED);
}

#[tokio::test]
async fn a_network_failure_is_a_provider_error_naming_the_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let base = format!("http://{address}/anthropic/v1");
    let provider = DeepSeekSearchProvider::with_options(options(base.clone()));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
    assert!(
        error
            .message()
            .starts_with("DeepSeek search request failed: "),
        "{error}"
    );
    assert!(
        error.message().contains(&format!(
            "The web request used endpoint \"{base}/messages\"."
        )),
        "{error}"
    );
}

#[tokio::test]
async fn a_prose_only_answer_is_a_provider_error_through_search() {
    let server = FakeServer::always(json_response(
        "200 OK",
        &json!({ "content": [{ "type": "text", "text": "no search happened" }] }),
    ))
    .await;
    let provider = DeepSeekSearchProvider::with_options(options(server.url("/v1")));
    let error = search(&provider, None).await.expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR);
    assert!(
        error
            .message()
            .contains("Search endpoint configuration is separate from chat."),
        "{error}"
    );
}

// web-search-deepseek plugin registration

/// A credentials port whose one value the test sets.
#[derive(Default)]
struct StoredCredentials(Mutex<Option<String>>);

impl Credentials for StoredCredentials {
    fn resolve<'a>(&'a self, reference: &'a CredentialRef) -> CredentialFuture<'a> {
        let value = (reference.as_str() == "DEEPSEEK_API_KEY")
            .then(|| self.0.lock().unwrap().clone())
            .flatten();
        Box::pin(async move {
            Ok(value.map(|value| ResolvedCredential {
                value,
                source: "file".into(),
            }))
        })
    }
}

/// A runtime with the seam set to DeepSeek and the given provider plugin.
async fn runtime(plugin: Option<WebSearchDeepSeekPlugin>) -> Runtime {
    let mut plugins: Vec<Box<dyn karaka_kernel::DynPlugin>> = vec![Box::new(
        WebPlugin::new(WebConfig {
            search_provider: Some(DEEPSEEK_PROVIDER_ID.into()),
            fetch_provider: None,
        })
        .with_lookup(Arc::new(|_| None)),
    )];
    if let Some(plugin) = plugin {
        plugins.push(Box::new(plugin));
    }
    Runtime::start(plugins).await.expect("the runtime starts")
}

fn config_with(base_url: String) -> DeepSeekSearchConfig {
    DeepSeekSearchConfig {
        api_key: Some("ds-key".into()),
        base_url: Some(base_url),
        ..DeepSeekSearchConfig::default()
    }
}

#[tokio::test]
async fn the_plugin_registers_the_provider_in_the_seam() {
    let server = search_server().await;
    let runtime = runtime(Some(
        WebSearchDeepSeekPlugin::new(config_with(server.url("/v1")))
            .with_lookup(Arc::new(|_| None)),
    ))
    .await;
    let result = runtime
        .get::<WebRuntime>()
        .search(&WebSearchRequest::new("q"), None)
        .await
        .expect("the search runs");
    assert!(!result.truncated);
    assert_eq!(result.sources.len(), 2);

    // Without the plugin, the configured provider is missing.
    let error = runtime_without_plugin().await;
    assert_eq!(error.code(), WEB_PROVIDER_CONFIGURED_MISSING);
}

async fn runtime_without_plugin() -> WebError {
    runtime(None)
        .await
        .get::<WebRuntime>()
        .search(&WebSearchRequest::new("q"), None)
        .await
        .expect_err("fails")
}

#[test]
fn the_config_refuses_a_zero_max_tokens() {
    let error =
        resolve_config(&json!({ "apiKey": "ds-key", "maxTokens": 0 })).expect_err("refused");
    assert_eq!(
        error,
        "web-search-deepseek: maxTokens (0) must be a whole number of at least 1"
    );
}

#[test]
fn the_config_refuses_a_zero_max_uses() {
    let error = resolve_config(&json!({ "apiKey": "ds-key", "maxUses": 0 })).expect_err("refused");
    assert_eq!(
        error,
        "web-search-deepseek: maxUses (0) must be a whole number of at least 1"
    );
}

#[test]
fn the_config_refuses_a_fractional_max_uses() {
    let error =
        resolve_config(&json!({ "apiKey": "ds-key", "maxUses": 1.5 })).expect_err("refused");
    assert_eq!(
        error,
        "web-search-deepseek: maxUses (1.5) must be a whole number of at least 1"
    );
}

/// Karaka's own: the rest of the row's checks, and its defaults.
#[test]
fn the_config_fills_in_dshs_defaults_and_refuses_what_dsh_would_not_write() {
    let config = resolve_config(&json!({})).expect("reads");
    assert_eq!(config, DeepSeekSearchConfig::default());
    assert_eq!(config.api_key_env, "DEEPSEEK_API_KEY");
    assert_eq!(config.model, "deepseek-v4-flash");
    assert_eq!(config.api_version, "2023-06-01");
    assert_eq!((config.max_tokens, config.max_uses), (4096, 5));
    assert_eq!(config.base_url, None);

    let config = resolve_config(&json!({
        "apiKey": "k", "apiKeyEnv": "SEARCH_KEY", "baseURL": "https://x.test/v1",
        "model": "m", "apiVersion": "v", "maxTokens": 10, "maxUses": 2,
    }))
    .expect("reads");
    assert_eq!(config.api_key.as_deref(), Some("k"));
    assert_eq!(config.api_key_env, "SEARCH_KEY");
    assert_eq!(config.base_url.as_deref(), Some("https://x.test/v1"));
    assert_eq!((config.max_tokens, config.max_uses), (10, 2));
    assert!(!format!("{config:?}").contains("\"k\""));

    assert!(
        resolve_config(&json!({ "baseUrl": "x" }))
            .expect_err("refused")
            .starts_with("web-search-deepseek: unknown key \"baseUrl\"")
    );
    assert_eq!(
        resolve_config(&json!({ "model": 1 })).expect_err("refused"),
        "web-search-deepseek: model (1) must be a string"
    );
    assert!(
        resolve_config(&json!({ "apiKeyEnv": "not a ref" }))
            .expect_err("refused")
            .starts_with("web-search-deepseek: apiKeyEnv: credential ref \"not a ref\"")
    );
}

#[tokio::test]
async fn the_environment_gives_the_key_and_the_defaults_fill_the_rest() {
    let server = search_server().await;
    let base = server.url("/anthropic/v1");
    let lookup = move |name: &str| match name {
        "DEEPSEEK_API_KEY" => Some("env-key".to_owned()),
        "DEEPSEEK_SEARCH_BASE_URL" => Some(base.clone()),
        _ => None,
    };
    let runtime = runtime(Some(
        WebSearchDeepSeekPlugin::new(DeepSeekSearchConfig::default()).with_lookup(Arc::new(lookup)),
    ))
    .await;
    runtime
        .get::<WebRuntime>()
        .search(&WebSearchRequest::new("q"), None)
        .await
        .expect("the search runs");
    let sent = &server.received()[0];
    assert_eq!(sent.line, "POST /anthropic/v1/messages HTTP/1.1");
    assert_eq!(sent.header("x-api-key"), Some("env-key"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    let body = sent.json();
    assert_eq!(body["model"], "deepseek-v4-flash");
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body["tools"][0]["max_uses"], 5);
}

#[tokio::test]
async fn the_key_is_resolved_at_each_search_so_a_stored_or_rotated_key_needs_no_restart() {
    let server = search_server().await;
    let stored = Arc::new(StoredCredentials::default());
    let runtime = Runtime::start(vec![
        Box::new(
            WebPlugin::new(WebConfig {
                search_provider: Some(DEEPSEEK_PROVIDER_ID.into()),
                fetch_provider: None,
            })
            .with_lookup(Arc::new(|_| None)),
        ),
        Box::new(CredentialsPlugin::with(
            Arc::clone(&stored) as Arc<dyn Credentials>
        )),
        Box::new(
            WebSearchDeepSeekPlugin::new(DeepSeekSearchConfig {
                base_url: Some(server.url("/v1")),
                ..DeepSeekSearchConfig::default()
            })
            .with_credentials()
            // The environment has a key, which the credentials port hides.
            .with_lookup(Arc::new(|_| Some("env-key".to_owned()))),
        ),
    ])
    .await
    .expect("the runtime starts");
    let web = runtime.get::<WebRuntime>();

    let error = web
        .search(&WebSearchRequest::new("missing"), None)
        .await
        .expect_err("no key yet");
    assert_eq!(error.code(), WEB_PROVIDER_CREDENTIAL_MISSING);

    *stored.0.lock().unwrap() = Some("stored-key".into());
    web.search(&WebSearchRequest::new("stored"), None)
        .await
        .expect("the search runs");
    *stored.0.lock().unwrap() = Some("rotated-key".into());
    web.search(&WebSearchRequest::new("rotated"), None)
        .await
        .expect("the search runs");

    let keys: Vec<Option<String>> = server
        .received()
        .iter()
        .map(|request| request.header("x-api-key").map(str::to_owned))
        .collect();
    assert_eq!(
        keys,
        [
            Some("stored-key".to_owned()),
            Some("rotated-key".to_owned())
        ]
    );
}

#[tokio::test]
async fn says_how_to_supply_a_key_when_neither_config_nor_environment_has_one() {
    let runtime = runtime(Some(
        WebSearchDeepSeekPlugin::new(DeepSeekSearchConfig::default())
            .with_lookup(Arc::new(|_| None)),
    ))
    .await;
    let error = runtime
        .get::<WebRuntime>()
        .search(&WebSearchRequest::new("q"), None)
        .await
        .expect_err("fails");
    assert_eq!(error.code(), WEB_PROVIDER_CREDENTIAL_MISSING);
    let message = error.message();
    let stored = message
        .find("store it through the credentials service")
        .expect("names the credentials service");
    assert!(message[stored..].contains("Models page"), "{message}");
}
