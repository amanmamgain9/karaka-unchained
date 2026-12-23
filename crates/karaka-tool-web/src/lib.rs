//! The model-facing web tools over the web seam (`karaka-web`). (dsh:
//! `packages/web/tool-web`, `dsh-tool-web`, 0.2.1-rc.2.)
//!
//! Only `web_search` is ported. This crate owns its schema, argument
//! checks, result cap, output and prompt guidance, never a provider: the
//! seam picks one when a search runs. The tool is registered when the
//! config enables it, whether or not a provider is usable; a search with
//! none fails with the seam's error.
//!
//! `web_fetch` isn't ported, so a config that enables it (dsh's default)
//! is refused rather than dropped.
//!
//! - `search.rs`: the `web_search` tool, its argument checks, the
//!   multi-query run and merge, the output, and the guidance's text.
//! - `trust.rs`: the label before web content.
//! - `lib.rs`: the row's config and the plugin.

mod search;
mod trust;

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_system_prompt::{Section, SectionOrder, SystemPrompt, Text};
use karaka_tools::ToolRegistry;
use karaka_web::WebRuntime;
use serde_json::Value;

pub use search::{
    DESCRIPTION, GUIDANCE_SEARCH_ONLY, GUIDANCE_SECTION, GUIDANCE_WITH_FETCH, NAME, TOOL_TIMEOUT,
    WEB_SEARCH_MAX_QUERIES, WEB_SEARCH_MAX_RESULTS, WebSearchTool, format_search_output, guidance,
    merge_search_results, parameters, parse_search_args, run_search_queries,
};
pub use trust::EXTERNAL_WEB_CONTENT_NOTICE;

/// The default budget of each web tool's call, in milliseconds. (dsh:
/// `DEFAULT_WEB_TOOL_TIMEOUT_MS`.)
pub const DEFAULT_WEB_TOOL_TIMEOUT_MS: u64 = 30_000;

/// The default cap on `web_fetch`'s output, in characters. (dsh:
/// `DEFAULT_FETCH_MAX_OUTPUT_CHARS`.)
pub const DEFAULT_FETCH_MAX_OUTPUT_CHARS: u64 = 200_000;

/// `web_fetch`'s name: whether an agent sees it picks the guidance.
const FETCH_NAME: &str = "web_fetch";

/// The config keys, in dsh's spelling.
const KEYS: [&str; 7] = [
    "search",
    "fetch",
    "searchMaxResults",
    "searchMaxQueries",
    "fetchTimeoutMs",
    "searchTimeoutMs",
    "fetchMaxOutputChars",
];

/// The `tool-web` row's config, every default filled in. (dsh: `Config`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolWebConfig {
    /// Register `web_search`; true by default.
    pub search: bool,
    /// Register `web_fetch`; true by default, as in dsh. It isn't ported,
    /// so true is refused.
    pub fetch: bool,
    /// The most sources one search returns; 8 by default.
    pub search_max_results: u64,
    /// The most queries one search takes; 4 by default.
    pub search_max_queries: u64,
    /// `web_fetch`'s budget, in milliseconds; read and checked only.
    pub fetch_timeout_ms: u64,
    /// `web_search`'s budget, in milliseconds; 30000 by default.
    pub search_timeout_ms: u64,
    /// `web_fetch`'s output cap, in characters; read and checked only.
    pub fetch_max_output_chars: u64,
}

impl Default for ToolWebConfig {
    fn default() -> Self {
        Self {
            search: true,
            fetch: true,
            search_max_results: WEB_SEARCH_MAX_RESULTS as u64,
            search_max_queries: WEB_SEARCH_MAX_QUERIES as u64,
            fetch_timeout_ms: DEFAULT_WEB_TOOL_TIMEOUT_MS,
            search_timeout_ms: DEFAULT_WEB_TOOL_TIMEOUT_MS,
            fetch_max_output_chars: DEFAULT_FETCH_MAX_OUTPUT_CHARS,
        }
    }
}

impl ToolWebConfig {
    /// dsh's checks when the plugin applies: every count, budget and cap
    /// a positive integer. Then Karaka's own: `fetch` must be off, since
    /// `web_fetch` isn't ported.
    ///
    /// # Errors
    ///
    /// dsh's `tool-web: <key> must be a positive integer`, or the refusal
    /// of `fetch`.
    pub fn check(&self) -> Result<(), String> {
        for (key, value) in [
            ("searchMaxResults", self.search_max_results),
            ("searchMaxQueries", self.search_max_queries),
            ("fetchTimeoutMs", self.fetch_timeout_ms),
            ("searchTimeoutMs", self.search_timeout_ms),
            ("fetchMaxOutputChars", self.fetch_max_output_chars),
        ] {
            if value < 1 {
                return Err(format!("tool-web: {key} must be a positive integer"));
            }
        }
        if self.fetch {
            return Err("tool-web: web_fetch isn't ported yet; set fetch: false".into());
        }
        Ok(())
    }
}

/// Reads the row's config as dsh's row writes it, camelCase, filling in
/// dsh's defaults, then [`ToolWebConfig::check`]s it.
///
/// # Errors
///
/// An unknown key, a value of the wrong kind, or a failed check. (Karaka's
/// own: dsh's schema drops an unknown key; Karaka's rows refuse one, as
/// the other rows do. A number that isn't a positive integer gets dsh's
/// message whatever its kind.)
pub fn resolve_config(config: &Value) -> Result<ToolWebConfig, String> {
    let Value::Object(map) = config else {
        return Err("tool-web: config must be an object".into());
    };
    if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!(
            "tool-web: unknown key \"{key}\" (allowed: {})",
            KEYS.join(", ")
        ));
    }
    let flag = |key: &str, default: bool| match map.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(format!("tool-web: {key} ({other}) must be true or false")),
    };
    let count = |key: &str, default: u64| match map.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .ok_or(format!("tool-web: {key} must be a positive integer")),
    };
    let defaults = ToolWebConfig::default();
    let config = ToolWebConfig {
        search: flag("search", defaults.search)?,
        fetch: flag("fetch", defaults.fetch)?,
        search_max_results: count("searchMaxResults", defaults.search_max_results)?,
        search_max_queries: count("searchMaxQueries", defaults.search_max_queries)?,
        fetch_timeout_ms: count("fetchTimeoutMs", defaults.fetch_timeout_ms)?,
        search_timeout_ms: count("searchTimeoutMs", defaults.search_timeout_ms)?,
        fetch_max_output_chars: count("fetchMaxOutputChars", defaults.fetch_max_output_chars)?,
    };
    config.check()?;
    Ok(config)
}

/// Registers `web_search` and its guidance when `search` is on. It
/// requires the tool registry, the web seam and the system prompt. (dsh:
/// the plugin's `apply`, with `inject` of `tools`, `web` and
/// `systemPrompt`.)
///
/// dsh's registrations are undone when its plugin unloads. Karaka's kernel
/// unloads no plugin, so they stay for the runtime's life.
#[derive(Clone, Copy, Debug)]
pub struct ToolWebPlugin {
    config: ToolWebConfig,
}

impl ToolWebPlugin {
    pub fn new(config: ToolWebConfig) -> Self {
        Self { config }
    }
}

impl Plugin for ToolWebPlugin {
    fn name(&self) -> &str {
        "tool-web"
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<ToolRegistry>(),
            PortId::of::<WebRuntime>(),
            PortId::of::<SystemPrompt>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let config = self.config;
        config.check()?;
        if !config.search {
            return Ok(());
        }
        let tools = ctx.get::<ToolRegistry>();
        // The section shows only to an agent that sees the tool, and names
        // `web_fetch` only to one that sees that too. (dsh:
        // `applyWebSearchTool`'s section.)
        let visible = Arc::clone(&tools);
        let _ = ctx.get::<SystemPrompt>().section(
            None,
            Section::new(
                GUIDANCE_SECTION,
                SectionOrder::ToolWebSearch.order(),
                Text::dynamic(move |context| {
                    let seen = |name: &str| visible.get(name, &context.chain).is_some();
                    guidance(seen(NAME), config.fetch && seen(FETCH_NAME)).to_owned()
                }),
            ),
        )?;
        tools.register(Arc::new(WebSearchTool::new(
            ctx.get::<WebRuntime>(),
            usize::try_from(config.search_max_results)?,
            usize::try_from(config.search_max_queries)?,
            config.search_timeout_ms,
        )))?;
        Ok(())
    }
}
