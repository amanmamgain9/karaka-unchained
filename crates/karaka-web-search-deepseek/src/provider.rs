//! [`DeepSeekSearchProvider`]: DeepSeek search through one
//! Anthropic-format Messages call with the native `web_search_20250305`
//! server tool. (dsh: `web-search-deepseek/src/provider.ts`.)
//!
//! Each search costs a model turn, but returns structured result blocks.
//! A response without them is an error, never prose to scrape. The wire
//! format and the HTTP client are the provider's own; it doesn't go
//! through the model seam.
//!
//! dsh also authenticates a search with the DeepSeek account token when
//! the session that asked runs on the `deepseek-account` route
//! (`resolveAccountToken`, sent as `x-dsh-auth-token`). Karaka has no
//! account route, so that is left out: every search uses the API key.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use karaka_credentials::CredentialRef;
use karaka_fs::AbortSignal;
use karaka_web::{
    Cause, SearchFuture, WEB_ABORTED, WEB_PROVIDER_CREDENTIAL_MISSING, WEB_PROVIDER_ERROR,
    WebError, WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::types::{AnthropicResponse, ContentBlock};

/// The id the provider registers under.
pub const DEEPSEEK_PROVIDER_ID: &str = "deepseek-official";

/// The search endpoint's base, `/v1` included; `/messages` is appended.
/// `DEEPSEEK_SEARCH_BASE_URL` overrides it, apart from the chat model's
/// endpoint. Both use the same API key.
pub const DEEPSEEK_DEFAULT_BASE_URL: &str = "https://api.deepseek.com/anthropic/v1";

/// The Anthropic-format model name.
pub const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-v4-flash";

/// The `anthropic-version` header.
pub const DEEPSEEK_DEFAULT_API_VERSION: &str = "2023-06-01";

/// The Messages call's `max_tokens`.
pub const DEEPSEEK_DEFAULT_MAX_TOKENS: u64 = 4096;

/// The most `web_search` uses in one call.
pub const DEEPSEEK_DEFAULT_MAX_USES: u64 = 5;

/// The credential reference named when no key is found and none is set.
const DEFAULT_API_KEY_ENV: &str = "DEEPSEEK_API_KEY";

/// The statuses `fetch` treats as redirects, which dsh's provider refuses
/// to follow (`redirect: 'error'`).
const REDIRECTS: [StatusCode; 5] = [
    StatusCode::MOVED_PERMANENTLY,
    StatusCode::FOUND,
    StatusCode::SEE_OTHER,
    StatusCode::TEMPORARY_REDIRECT,
    StatusCode::PERMANENT_REDIRECT,
];

/// The exact request one search sends, with no secret in it, recorded just
/// before it is sent. (dsh: `DeepSeekSearchLlmRequest`, the payload of the
/// `web/deepseek-search-llm-request` session event.)
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeepSeekSearchLlmRequest {
    /// The whole Messages endpoint.
    pub endpoint: String,
    /// The `anthropic-version` header.
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    /// The exact JSON body: `model`, `max_tokens`, `messages`, `tools`,
    /// and `thinking`, always `disabled`, since the provider discards the
    /// generated text and nothing would read the reasoning.
    pub body: Value,
}

/// What a key resolver resolves to: the key, `None` when none is
/// configured, or why the resolver failed.
pub type KeyFuture = Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send>>;

/// Resolves the API key for one search.
pub type ResolveApiKey = Arc<dyn Fn() -> KeyFuture + Send + Sync>;

/// Records a search's request before it is sent.
pub type RecordRequest = Arc<dyn Fn(&DeepSeekSearchLlmRequest) + Send + Sync>;

/// One search's settings, every default already filled in. (dsh:
/// `DeepSeekSearchProviderOptions`, without `resolveAccountToken`.)
#[derive(Clone)]
pub struct DeepSeekSearchProviderOptions {
    /// A literal key; when set and not empty it wins over
    /// [`resolve_api_key`](Self::resolve_api_key).
    pub api_key: Option<String>,
    /// Resolves the current key for one search.
    pub resolve_api_key: Option<ResolveApiKey>,
    /// The reference the missing-key message names; `DEEPSEEK_API_KEY`
    /// when unset.
    pub api_key_env: Option<CredentialRef>,
    /// The endpoint's base; `/messages` is appended.
    pub base_url: String,
    pub model: String,
    pub api_version: String,
    /// The Messages call's `max_tokens`.
    pub max_tokens: u64,
    /// The most `web_search` uses in one call.
    pub max_uses: u64,
    /// Records the exact request just before it is sent.
    ///
    /// dsh lets a throw here stop the request. Karaka's recorder can't
    /// fail: nothing records yet (Karaka has no current initiator to
    /// append the event to), and a panic stops the request anyway.
    /// (Karaka's own.)
    pub record_request: Option<RecordRequest>,
}

impl DeepSeekSearchProviderOptions {
    /// dsh's defaults, with no key.
    pub fn new() -> Self {
        Self {
            api_key: None,
            resolve_api_key: None,
            api_key_env: None,
            base_url: DEEPSEEK_DEFAULT_BASE_URL.into(),
            model: DEEPSEEK_DEFAULT_MODEL.into(),
            api_version: DEEPSEEK_DEFAULT_API_VERSION.into(),
            max_tokens: DEEPSEEK_DEFAULT_MAX_TOKENS,
            max_uses: DEEPSEEK_DEFAULT_MAX_USES,
            record_request: None,
        }
    }
}

impl Default for DeepSeekSearchProviderOptions {
    fn default() -> Self {
        Self::new()
    }
}

// The key is a secret, so it's never printed.
impl fmt::Debug for DeepSeekSearchProviderOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekSearchProviderOptions")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("resolve_api_key", &self.resolve_api_key.is_some())
            .field("api_key_env", &self.api_key_env)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_version", &self.api_version)
            .field("max_tokens", &self.max_tokens)
            .field("max_uses", &self.max_uses)
            .field("record_request", &self.record_request.is_some())
            .finish()
    }
}

/// Every `text` block's citations, as `url` to `cited_text`, the first
/// for each URL. This is where snippets come from: a `web_search_result`
/// has a URL, a title and a page age, but usually no excerpt; the excerpt
/// is in a `text` block's citation of the same URL. A citation without a
/// URL or text is skipped. (dsh: `citationSnippets`.)
pub fn citation_snippets(blocks: &[ContentBlock]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for block in blocks {
        let ContentBlock::Text {
            citations: Some(citations),
            ..
        } = block
        else {
            continue;
        };
        for cite in citations {
            if let (Some(url), Some(text)) = (&cite.url, &cite.cited_text)
                && !url.is_empty()
                && !text.is_empty()
                && !map.contains_key(url)
            {
                map.insert(url.clone(), text.clone());
            }
        }
    }
    map
}

/// A Messages response as a search result: each `web_search_result` in
/// the `web_search_tool_result` blocks becomes a source, with its
/// citation's excerpt as the snippet, once per URL (a call that searched
/// more than once can return a URL twice; the first wins). The seam cuts
/// to `max_results`, so `truncated` is always false here. (dsh:
/// `mapAnthropicResponse`.)
///
/// # Errors
///
/// `WEB_PROVIDER_ERROR` when there is no `web_search_tool_result` block:
/// the call may not have searched. Also when a `web_search_result` has no
/// URL, where dsh's code fails reading it. (Karaka's own wording.)
pub fn map_anthropic_response(response: &AnthropicResponse) -> Result<WebSearchResult, WebError> {
    let blocks = response.content.as_deref().unwrap_or_default();
    let result_blocks: Vec<&[crate::types::WebSearchResultItem]> = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::WebSearchToolResult { content } => {
                Some(content.as_deref().unwrap_or_default())
            }
            _ => None,
        })
        .collect();
    if result_blocks.is_empty() {
        return Err(WebError::new(
            "DeepSeek returned no web_search_tool_result blocks; the request may not have triggered native web search",
            WEB_PROVIDER_ERROR,
        ));
    }

    let snippets = citation_snippets(blocks);
    let mut seen = std::collections::HashSet::new();
    let mut sources = Vec::new();
    for items in result_blocks {
        for item in items {
            if item.kind != "web_search_result" {
                continue;
            }
            let Some(url) = &item.url else {
                return Err(WebError::new(
                    "DeepSeek returned an unprocessable response body: a web_search_result has no url",
                    WEB_PROVIDER_ERROR,
                ));
            };
            if url.is_empty() || !seen.insert(url.clone()) {
                continue;
            }
            let present = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
            sources.push(WebSearchSource {
                url: url.clone(),
                title: present(&item.title),
                snippet: snippets.get(url).filter(|s| !s.is_empty()).cloned(),
                published_at: present(&item.page_age),
            });
        }
    }
    Ok(WebSearchResult {
        content: None,
        sources,
        truncated: false,
    })
}

/// The settings for the next search.
type ResolveOptions = Arc<dyn Fn() -> DeepSeekSearchProviderOptions + Send + Sync>;

/// The DeepSeek search provider. It follows no redirect: one fails the
/// search with `WEB_PROVIDER_ERROR`, so the key never goes to a server it
/// wasn't meant for. A failure after the request is sent names the
/// endpoint and says how the user can change it. (dsh:
/// `DeepSeekSearchProvider`.)
pub struct DeepSeekSearchProvider {
    resolve_options: ResolveOptions,
    client: Client,
}

impl fmt::Debug for DeepSeekSearchProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekSearchProvider")
            .finish_non_exhaustive()
    }
}

impl DeepSeekSearchProvider {
    /// A provider that reads its settings from `resolve_options` once at
    /// the start of each search, so one search never mixes two sets of
    /// settings.
    ///
    /// The client has no timeout, as dsh's `fetch` has none: the
    /// `web_search` tool bounds the call (`searchTimeoutMs`).
    pub fn new(
        resolve_options: impl Fn() -> DeepSeekSearchProviderOptions + Send + Sync + 'static,
    ) -> Self {
        let client = Client::builder()
            // dsh refuses redirects (`redirect: 'error'`), so the key and
            // the query never reach a server they weren't meant for
            // (`web/AGENTS.md`). reqwest would follow them, and send the
            // `x-api-key` header along.
            .redirect(Policy::none())
            .build()
            .expect("the HTTP client fails to build only if TLS can't start");
        Self {
            resolve_options: Arc::new(resolve_options),
            client,
        }
    }

    /// A provider whose settings never change.
    pub fn with_options(options: DeepSeekSearchProviderOptions) -> Self {
        Self::new(move || options.clone())
    }

    async fn run(
        &self,
        request: &WebSearchRequest,
        signal: Option<&AbortSignal>,
    ) -> Result<WebSearchResult, WebError> {
        // One snapshot for the whole search: resolving the key waits, and
        // a key resolved for one endpoint must not go to another.
        let options = (self.resolve_options)();
        let endpoint = format!("{}/messages", options.base_url);
        let api_key = api_key(&options, signal).await?;
        throw_if_aborted(signal)?;
        let body = json!({
            "model": options.model,
            "max_tokens": options.max_tokens,
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": format!("Perform a web search for the query: {}", request.query),
                }],
            }],
            "tools": [{
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": options.max_uses,
            }],
            "thinking": { "type": "disabled" },
        });
        if let Some(record) = &options.record_request {
            record(&DeepSeekSearchLlmRequest {
                endpoint: endpoint.clone(),
                api_version: options.api_version.clone(),
                body: body.clone(),
            });
        }
        throw_if_aborted(signal)?;

        // Both values are marked sensitive, which keeps the key out of
        // reqwest's debug output, as `karaka-anthropic` does.
        let sensitive = |value: String| {
            reqwest::header::HeaderValue::from_str(&value).map(|mut value| {
                value.set_sensitive(true);
                value
            })
        };
        let (Ok(x_api_key), Ok(bearer)) = (
            sensitive(api_key.clone()),
            sensitive(format!("Bearer {api_key}")),
        ) else {
            return Err(WebError::new(
                "the DeepSeek API key has characters that can't go in an HTTP header",
                WEB_PROVIDER_ERROR,
            ));
        };
        // dsh's own `user-agent` names dsh, so it's left out, as
        // `karaka-anthropic` leaves it out.
        let send = self
            .client
            .post(&endpoint)
            // Official DeepSeek reads `x-api-key`; an Anthropic-compatible
            // proxy may read `Authorization: Bearer`. Both are sent.
            .header("x-api-key", x_api_key)
            .header("authorization", bearer)
            .header("anthropic-version", &options.api_version)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(body.to_string())
            .send();
        let response = match abortable(send, signal).await? {
            Ok(response) => response,
            Err(error) => {
                return Err(search_endpoint_error(
                    &endpoint,
                    &format!("DeepSeek search request failed: {}", error_chain(&error)),
                    Some(Arc::new(error)),
                ));
            }
        };

        let status = response.status();
        if REDIRECTS.contains(&status) {
            // dsh's `fetch` fails on a redirect before anything follows it,
            // and that failure takes this path.
            return Err(search_endpoint_error(
                &endpoint,
                &format!(
                    "DeepSeek search request failed: the server answered HTTP {}, a redirect, which is not followed",
                    status.as_u16()
                ),
                None,
            ));
        }

        if !status.is_success() {
            let mut message = format!("DeepSeek API error (HTTP {})", status.as_u16());
            // A body that can't be read or parsed costs only the detail;
            // a cancel while reading it is still a cancel.
            if let Ok(bytes) = abortable(response.bytes(), signal).await?
                && let Some(detail) = error_detail(&bytes)
            {
                message.push_str(": ");
                message.push_str(&detail);
            }
            return Err(search_endpoint_error(&endpoint, &message, None));
        }

        let bytes = match abortable(response.bytes(), signal).await? {
            Ok(bytes) => bytes,
            Err(error) => {
                let message = format!(
                    "DeepSeek returned an unprocessable response body: {}",
                    error_chain(&error)
                );
                return Err(search_endpoint_error(
                    &endpoint,
                    &message,
                    Some(Arc::new(error)),
                ));
            }
        };
        let payload: AnthropicResponse = match serde_json::from_slice(&bytes) {
            Ok(payload) => payload,
            Err(error) => {
                let message = format!("DeepSeek returned an unprocessable response body: {error}");
                return Err(search_endpoint_error(
                    &endpoint,
                    &message,
                    Some(Arc::new(error)),
                ));
            }
        };
        map_anthropic_response(&payload).map_err(|error| {
            let message = error.message().to_owned();
            search_endpoint_error(&endpoint, &message, Some(Arc::new(error)))
        })
    }
}

impl WebSearchProvider for DeepSeekSearchProvider {
    fn id(&self) -> &str {
        DEEPSEEK_PROVIDER_ID
    }

    /// A key or a way to resolve one, a base URL that parses, and limits
    /// above zero. (dsh: `available`; a fractional limit can't be written
    /// in Karaka's types.)
    fn available(&self) -> bool {
        let options = (self.resolve_options)();
        (options.api_key.as_ref().is_some_and(|key| !key.is_empty())
            || options.resolve_api_key.is_some())
            && reqwest::Url::parse(&options.base_url).is_ok()
            && options.max_tokens > 0
            && options.max_uses > 0
    }

    fn search<'a>(
        &'a self,
        request: &'a WebSearchRequest,
        signal: Option<&'a AbortSignal>,
    ) -> SearchFuture<'a> {
        Box::pin(self.run(request, signal))
    }
}

/// The key for one search: the literal one, else the resolver's. (dsh:
/// `apiKey`.)
///
/// # Errors
///
/// `WEB_ABORTED`, a resolver's failure, or `WEB_PROVIDER_CREDENTIAL_MISSING`.
async fn api_key(
    options: &DeepSeekSearchProviderOptions,
    signal: Option<&AbortSignal>,
) -> Result<String, WebError> {
    throw_if_aborted(signal)?;
    if let Some(key) = options.api_key.as_ref().filter(|key| !key.is_empty()) {
        return Ok(key.clone());
    }
    let resolved = match &options.resolve_api_key {
        Some(resolve) => resolve_credential(resolve, signal).await?,
        None => None,
    };
    if let Some(key) = resolved.filter(|key| !key.is_empty()) {
        return Ok(key);
    }
    let reference = options
        .api_key_env
        .as_ref()
        .map_or(DEFAULT_API_KEY_ENV, CredentialRef::as_str);
    // dsh's message ends by pointing a DeepSeek Account conversation at
    // its sign-in; Karaka has no account route, so that clause is left
    // out. (Karaka's own.)
    Err(WebError::new(
        format!(
            "DeepSeek search has no API key for \"{reference}\"; store it through the credentials service \
             (the web Models page writes it), export it in the launching environment, or set a literal \
             \"apiKey\" in the web-search-deepseek config"
        ),
        WEB_PROVIDER_CREDENTIAL_MISSING,
    ))
}

/// Runs the key resolver under the search's cancel; a cancelled search
/// never starts it. (dsh: `resolveCredential`.)
async fn resolve_credential(
    resolve: &ResolveApiKey,
    signal: Option<&AbortSignal>,
) -> Result<Option<String>, WebError> {
    throw_if_aborted(signal)?;
    match abortable(resolve(), signal).await? {
        Ok(key) => Ok(key),
        // dsh renders the rejection with `String(error)`, which reads
        // `Error: <message>` for an `Error`; the prefix is kept so the
        // text matches.
        Err(error) => Err(WebError::new(
            format!("DeepSeek search credential resolution failed: Error: {error}"),
            WEB_PROVIDER_ERROR,
        )
        .caused_by(Cause::from(
            Box::<dyn std::error::Error + Send + Sync>::from(error),
        ))),
    }
}

/// Awaits `future` unless `signal` fires first. A signal that has
/// already fired wins. (dsh: `abortable`, and `fetch`'s `signal`.)
async fn abortable<T>(
    future: impl Future<Output = T>,
    signal: Option<&AbortSignal>,
) -> Result<T, WebError> {
    match signal {
        None => Ok(future.await),
        Some(signal) => tokio::select! {
            biased;
            () = signal.wait() => Err(search_aborted()),
            value = future => Ok(value),
        },
    }
}

/// (dsh: `throwIfSearchAborted`.)
fn throw_if_aborted(signal: Option<&AbortSignal>) -> Result<(), WebError> {
    if signal.is_some_and(AbortSignal::is_aborted) {
        Err(search_aborted())
    } else {
        Ok(())
    }
}

/// The provider's cancel error. dsh keeps the signal's reason as the
/// cause; a Karaka signal has none. (dsh: `searchAborted`.)
fn search_aborted() -> WebError {
    WebError::new("DeepSeek search aborted", WEB_ABORTED)
}

/// `message`, with where the request went and how the user can change it,
/// for a failure after the request was sent. (dsh: `searchEndpointError`.)
fn search_endpoint_error(endpoint: &str, message: &str, cause: Option<Cause>) -> WebError {
    let quoted = serde_json::to_string(endpoint).expect("a string always serializes");
    let error = WebError::new(
        format!(
            "{message}\n\nThe web request used endpoint {quoted}. \
             Search endpoint configuration is separate from chat. If that endpoint is not intended, \
             guide the user to Plugins > Built-in plugin settings > Web search, where they can \
             change and save Messages API base URL. If that settings page is unavailable, the user can set \
             web-search-deepseek.baseURL to a trusted DeepSeek endpoint. Only the user should choose or change the endpoint."
        ),
        WEB_PROVIDER_ERROR,
    );
    match cause {
        Some(cause) => error.caused_by(cause),
        None => error,
    }
}

/// The detail in an error body: `error` when it is a string, else
/// `error.message`, else `message`; nothing when that isn't a non-empty
/// string, or the body isn't JSON. (dsh: the `!response.ok` branch, over
/// `AnthropicError`.)
fn error_detail(bytes: &[u8]) -> Option<String> {
    let parsed: Value = serde_json::from_slice(bytes).ok()?;
    let detail = match parsed.get("error") {
        Some(Value::String(detail)) => Some(detail.as_str()),
        error => match error
            .and_then(|error| error.get("message"))
            .filter(|message| !message.is_null())
        {
            Some(message) => message.as_str(),
            None => parsed.get("message").and_then(Value::as_str),
        },
    };
    detail
        .filter(|detail| !detail.is_empty())
        .map(str::to_owned)
}

/// reqwest's message and every cause under it, as "error sending
/// request: connection refused".
fn error_chain(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}
