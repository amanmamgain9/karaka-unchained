//! A web search provider backed by DeepSeek. (dsh:
//! `packages/web/web-search-deepseek`, `dsh-web-search-deepseek`.)
//!
//! [`DeepSeekSearchProvider`] sends one Anthropic-format Messages call to
//! DeepSeek with the native `web_search_20250305` server tool, and reads
//! the sources out of the `web_search_tool_result` blocks, with snippets
//! from the text's citations. [`WebSearchDeepSeekPlugin`] registers it in
//! the web seam (`karaka-web`) as `deepseek-official`.
//!
//! - `types.rs`: the Messages response, as far as the provider reads it.
//! - `provider.rs`: the provider, its settings, the request, the
//!   response's mapping, and the errors.
//! - `plugin.rs`: the row's config, the key's resolution, and the plugin.

mod plugin;
mod provider;
mod types;

pub use plugin::{
    DeepSeekSearchConfig, SEARCH_BASE_URL_ENV, WebSearchDeepSeekPlugin, resolve_config,
};
pub use provider::{
    DEEPSEEK_DEFAULT_API_VERSION, DEEPSEEK_DEFAULT_BASE_URL, DEEPSEEK_DEFAULT_MAX_TOKENS,
    DEEPSEEK_DEFAULT_MAX_USES, DEEPSEEK_DEFAULT_MODEL, DEEPSEEK_PROVIDER_ID,
    DeepSeekSearchLlmRequest, DeepSeekSearchProvider, DeepSeekSearchProviderOptions, KeyFuture,
    RecordRequest, ResolveApiKey, citation_snippets, map_anthropic_response,
};
pub use types::{AnthropicResponse, CitationLocation, ContentBlock, WebSearchResultItem};
