//! The provider's own wire types for DeepSeek's Anthropic-compatible
//! Messages API. The sources and their quoted excerpts arrive in separate
//! blocks; the provider joins them by URL. They don't depend on the model
//! seam. (dsh: `web-search-deepseek/src/types.ts`.)
//!
//! Only what the provider reads is typed; any other field is ignored, as
//! dsh ignores it.

use serde::Deserialize;

/// One item inside a `web_search_tool_result` block. (dsh:
/// `WebSearchResultItem`.)
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct WebSearchResultItem {
    /// `web_search_result` for a source; other kinds are skipped.
    #[serde(rename = "type")]
    pub kind: String,
    /// dsh types it as always there. Karaka reads it as optional, so an
    /// item of another kind without one still reads, as dsh skips such an
    /// item before it looks at the URL. (Karaka's own.)
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// How old the page is, as the provider writes it; becomes
    /// `published_at`.
    #[serde(default)]
    pub page_age: Option<String>,
}

/// One citation inside a `text` block: where a snippet comes from. (dsh:
/// `CitationLocation`.)
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct CitationLocation {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub cited_text: Option<String>,
}

/// One content block. Only `web_search_tool_result` and `text` are read.
/// (dsh: `ContentBlock`, `WebSearchToolResultBlock` and `TextBlock`.)
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum ContentBlock {
    /// The sources.
    #[serde(rename = "web_search_tool_result")]
    WebSearchToolResult {
        #[serde(default)]
        content: Option<Vec<WebSearchResultItem>>,
    },
    /// The model's prose, with its citations.
    #[serde(rename = "text")]
    Text {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        citations: Option<Vec<CitationLocation>>,
    },
    /// Any other block, such as `server_tool_use`.
    #[serde(other)]
    Other,
}

/// The Messages response. (dsh: `AnthropicResponse`.)
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct AnthropicResponse {
    #[serde(default)]
    pub content: Option<Vec<ContentBlock>>,
}
