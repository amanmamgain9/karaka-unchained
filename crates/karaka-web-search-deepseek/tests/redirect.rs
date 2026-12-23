//! The provider follows no redirect, so the key and the query never reach
//! the redirect's target. Real HTTP, because only a real server shows
//! whether the target was contacted. Ported from dsh's
//! `web-search-deepseek/tests/redirect.spec.ts`, as `web/AGENTS.md` asks.

mod support;

use std::time::Duration;

use karaka_web::{WEB_PROVIDER_ERROR, WebSearchProvider, WebSearchRequest};
use karaka_web_search_deepseek::{DeepSeekSearchProvider, DeepSeekSearchProviderOptions};
use support::{FakeServer, Reply, http_response};
use tokio::net::TcpListener;

const TEST_API_KEY: &str = "redirect-test-key";
const TEST_QUERY: &str = "private redirect query";

/// A server that redirects every request to `location` with `status`.
async fn redirecting(status: &str, location: String) -> FakeServer {
    let response = http_response(status, &[("location", &location)], "");
    FakeServer::start(move |_| Reply::Respond(response.clone())).await
}

/// The search fails with `WEB_PROVIDER_ERROR`, and nothing connects to
/// where the redirect pointed.
async fn rejects_before_contacting_location(status: &str) {
    let target = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let location = format!("http://{}/collect", target.local_addr().expect("address"));
    let source = redirecting(status, location).await;
    let provider = DeepSeekSearchProvider::with_options(DeepSeekSearchProviderOptions {
        api_key: Some(TEST_API_KEY.into()),
        base_url: source.url("/v1"),
        model: "deepseek-chat".into(),
        max_tokens: 32,
        max_uses: 1,
        ..DeepSeekSearchProviderOptions::new()
    });

    // A followed redirect would hang on the silent target, so the search
    // is bounded: a regression fails here rather than hanging.
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        provider.search(&WebSearchRequest::new(TEST_QUERY), None),
    )
    .await
    .expect("the search ends without contacting the target")
    .expect_err("the search fails");
    assert_eq!(error.code(), WEB_PROVIDER_ERROR, "{error}");
    assert!(error.message().contains("a redirect"), "{error}");
    // The configured endpoint necessarily got the request.
    assert_eq!(source.received()[0].header("x-api-key"), Some(TEST_API_KEY));

    let followed = tokio::time::timeout(Duration::from_millis(200), target.accept()).await;
    assert!(followed.is_err(), "the redirect was followed");
}

#[tokio::test]
async fn rejects_http_301_before_contacting_location() {
    rejects_before_contacting_location("301 Moved Permanently").await;
}

#[tokio::test]
async fn rejects_http_302_before_contacting_location() {
    rejects_before_contacting_location("302 Found").await;
}

#[tokio::test]
async fn rejects_http_303_before_contacting_location() {
    rejects_before_contacting_location("303 See Other").await;
}

#[tokio::test]
async fn rejects_http_307_before_contacting_location() {
    rejects_before_contacting_location("307 Temporary Redirect").await;
}

#[tokio::test]
async fn rejects_http_308_before_contacting_location() {
    rejects_before_contacting_location("308 Permanent Redirect").await;
}

/// Why the policy matters: a client left to follow a 307 sends the
/// custom credential header and the POST body on to the target.
#[tokio::test]
async fn a_client_following_a_307_forwards_the_credential_and_the_body() {
    let target = FakeServer::always(http_response("204 No Content", &[], "")).await;
    let source = redirecting("307 Temporary Redirect", target.url("/collect")).await;
    let body = serde_json::json!({ "query": TEST_QUERY }).to_string();

    reqwest::Client::new()
        .post(source.url("/307"))
        .header("x-api-key", TEST_API_KEY)
        .header("authorization", format!("Bearer {TEST_API_KEY}"))
        .header("content-type", "application/json")
        .body(body.clone())
        .send()
        .await
        .expect("the redirect is followed");

    let received = target.received();
    assert_eq!(received.len(), 1);
    assert!(received[0].line.starts_with("POST "), "{:?}", received[0]);
    assert_eq!(received[0].body, body);
    assert_eq!(received[0].header("x-api-key"), Some(TEST_API_KEY));
}
