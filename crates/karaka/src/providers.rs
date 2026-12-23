//! Model provider rows of `KARAKA_PLUGINS`, named as Karaka's profile and
//! Play This Life name them: each row registers its routes, side by side,
//! as dsh mounts one adapter per row.
//!
//! - `llm-deepseek` (`@deepseek-ai/dsh-llm-deepseek-api-key`): dsh's
//!   official DeepSeek route, `deepseek-official`, with the keys Karaka's
//!   DeepSeek profile honours: `apiKeyEnv` (`DEEPSEEK_API_KEY` unless set),
//!   `baseURL` (else `DEEPSEEK_BASE_URL`, else DeepSeek's), `thinking`,
//!   `reasoningEffort`, `maxTokens`, `defaultContextWindow` and `models`
//!   (`id`, `contextWindow`, `maxTokens`, and `inputModalities` or
//!   `input`). (dsh:
//!   `llm/llm-deepseek-api-key/src/config.ts`, `llm/llm-deepseek/src/config.ts:91-110`.)
//!
//! - `llm-pi-ai` (`@deepseek-ai/dsh-llm-pi-ai`): one route per entry of
//!   `providers`, keyed by route, served by Karaka's Anthropic adapter for
//!   pi-ai's `anthropic-messages` and its OpenAI-compatible one for
//!   `openai-completions`. Each takes `apiKeyEnv`, `api` (else pi-ai's
//!   catalog's, for `anthropic` and `deepseek`), `baseURL` (else the
//!   catalog's), `models` (`id`, `contextWindow`, `maxTokens`,
//!   `input`), `defaultContextWindow`, `defaultMaxTokens` (Anthropic), `reasoning`,
//!   `cacheRetention` (Anthropic) and `displayName`, which nothing shows.
//!   (dsh: `llm/llm-pi-ai/src/config.ts:323-345`, `catalog.ts:857-986`.)
//!
//! A key dsh's row takes that Karaka's adapter can't honour, such as the
//! image and file limits, is refused rather than ignored. A route's key is
//! its `apiKeyEnv` resolved through the credentials, once, at start; a
//! route whose key nothing supplies is still registered, and refuses each
//! call in dsh's words, as dsh's adapter fails the request that finds no
//! key.

use karaka_anthropic::{AnthropicConfig, CacheMode, DeepSeekThinking, Profile, ThinkingDisplay};
use karaka_model::{Effort, Modality, ModelEntry};
use karaka_openai::OpenAiConfig;
use serde_json::{Map, Value};

use crate::config::Provider;
use crate::presets::{object, string};

/// dsh's official DeepSeek route. (dsh: `PROVIDER`,
/// `llm-deepseek-api-key/src/index.ts:15`.)
pub const DEEPSEEK_ROUTE: &str = "deepseek-official";

/// The keys a dsh `llm-deepseek` row may set that Karaka's DeepSeek
/// profile can't honour. (dsh: `deepSeekConfigFields`.)
const DEEPSEEK_UNHONOURED: [&str; 12] = [
    "streamIdleTimeoutMs",
    "maxRequestFilesBytes",
    "maxInlineRequestImageBytes",
    "maxImagesPerRequest",
    "imageOffloadByteQuantum",
    "inlineImageOffloadByteQuantum",
    "imageOffloadCountQuantum",
    "filesApiTimeoutMs",
    "fileExpiresAfterSeconds",
    "fileRefreshMarginSeconds",
    "fileQuotaCleanupBatch",
    "retryPolicy",
];

const DEEPSEEK_KEYS: [&str; 7] = [
    "apiKeyEnv",
    "baseURL",
    "thinking",
    "reasoningEffort",
    "maxTokens",
    "defaultContextWindow",
    "models",
];

/// One provider row, and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRow {
    pub at: String,
    pub routes: Vec<RouteRow>,
}

/// One route a row registers.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteRow {
    pub route: String,
    /// The credential reference its key resolves from.
    pub api_key_env: String,
    /// Whether the row named it. An unnamed one is pi-ai's own environment
    /// discovery: the process environment, not the credentials.
    pub named: bool,
    pub adapter: Adapter,
    pub base_url: Option<String>,
    pub effort: Option<Effort>,
    pub max_tokens: Option<u32>,
    pub context_window: Option<u64>,
    /// `None` serves the route's catalog.
    pub models: Option<Vec<ModelEntry>>,
}

/// Which of Karaka's adapters serves a route, with what only it takes.
#[derive(Clone, Debug, PartialEq)]
pub enum Adapter {
    /// The Anthropic crate's DeepSeek profile.
    DeepSeek { thinking: Option<DeepSeekThinking> },
    /// The Anthropic crate's Anthropic profile, for pi-ai's
    /// `anthropic-messages`.
    Anthropic { cache: CacheMode },
    /// The OpenAI-compatible crate, for pi-ai's `openai-completions`.
    OpenAi,
}

impl RouteRow {
    /// The model a session uses when nothing picks one: the first the row
    /// lists, else the route's own default.
    pub fn default_model(&self) -> String {
        if let Some(first) = self.models.as_ref().and_then(|models| models.first()) {
            return first.id.clone();
        }
        match self.adapter {
            Adapter::DeepSeek { .. } => crate::config::DEFAULT_DEEPSEEK_MODEL.to_owned(),
            Adapter::Anthropic { .. } if self.route == "anthropic" => {
                crate::config::DEFAULT_ANTHROPIC_MODEL.to_owned()
            }
            Adapter::Anthropic { .. } | Adapter::OpenAi => {
                karaka_model::installed_catalog(&self.route)
                    .and_then(|models| models.first())
                    .map(|model| model.id.to_owned())
                    .unwrap_or_default()
            }
        }
    }

    /// The route's provider, its key resolved through `credential`, and,
    /// when nothing supplies the key, the message each call is refused
    /// with.
    pub fn provider(
        &self,
        credential: &dyn Fn(&str) -> Option<String>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> (Provider, Option<String>) {
        let lookup = if self.named { credential } else { env };
        let key = Some(self.api_key_env.as_str())
            .filter(|name| !name.is_empty())
            .and_then(lookup)
            .filter(|key| !key.trim().is_empty());
        // An OpenAI-compatible route that names no key needs none, as a
        // local server doesn't.
        let needs_key = self.named || !matches!(self.adapter, Adapter::OpenAi);
        let missing = (key.is_none() && needs_key).then(|| self.missing_key());
        if let Adapter::OpenAi = self.adapter {
            return (
                Provider::OpenAi(OpenAiConfig {
                    route: self.route.clone(),
                    base_url: self.base_url.clone().unwrap_or_default(),
                    api_key: key.or_else(|| missing.is_some().then(|| "unset".into())),
                    default_effort: self.effort,
                    thinking: None,
                    max_tokens_field: Default::default(),
                    system_messages_in_history: false,
                    retry_policy: None,
                    models: self.models.clone().unwrap_or_default(),
                    default_context_window: self.context_window,
                }),
                missing,
            );
        }
        // Never sent: the route refuses each call first.
        let api_key = key.unwrap_or_else(|| "unset".into());
        match &self.adapter {
            Adapter::DeepSeek { thinking } => (
                Provider::DeepSeek(AnthropicConfig {
                    route: self.route.clone(),
                    api_key,
                    // dsh: `config.baseURL ?? DEEPSEEK_BASE_URL ?? public`
                    // (`llm-deepseek/src/config.ts:300`).
                    base_url: self.base_url.clone().or_else(|| env("DEEPSEEK_BASE_URL")),
                    default_max_tokens: self.max_tokens,
                    default_effort: self.effort,
                    thinking_display: None,
                    cache: CacheMode::default(),
                    profile: Profile::DeepSeek,
                    thinking: *thinking,
                    retry_policy: None,
                    models: self.models.clone(),
                    default_context_window: self.context_window,
                }),
                missing,
            ),
            Adapter::Anthropic { cache } => (
                Provider::Anthropic(AnthropicConfig {
                    route: self.route.clone(),
                    api_key,
                    base_url: self.base_url.clone(),
                    default_max_tokens: self.max_tokens,
                    default_effort: self.effort,
                    // The answer printer shows reasoning, as for
                    // `KARAKA_PROVIDER=anthropic`.
                    thinking_display: Some(ThinkingDisplay::Summarized),
                    cache: *cache,
                    profile: Profile::Anthropic,
                    thinking: None,
                    retry_policy: None,
                    models: self.models.clone(),
                    default_context_window: self.context_window,
                }),
                missing,
            ),
            Adapter::OpenAi => unreachable!("built above"),
        }
    }

    /// dsh's words for a route with no key, with the store Karaka reads in
    /// place of dsh's Models page. (dsh: `llm-deepseek-api-key/src/index.ts:30-33`.)
    fn missing_key(&self) -> String {
        let reference = &self.api_key_env;
        match self.adapter {
            Adapter::DeepSeek { .. } => format!(
                "llm-deepseek: no API key for provider route \"{}\"; store {reference} through \
                 the credentials service (the store $DSH_HOME/.credentials.yaml), or export \
                 {reference} in the launching environment",
                self.route
            ),
            // dsh: `llm-pi-ai/src/index.ts:205-209`.
            _ if self.named => format!(
                "llm-pi-ai: no credential for provider route \"{}\"; its profile resolves \
                 {reference}, which is not set — store {reference} through the credentials \
                 service (the store $DSH_HOME/.credentials.yaml) or export it, and remove \
                 apiKeyEnv only if this provider should authenticate from pi-ai's own \
                 environment discovery",
                self.route
            ),
            _ => format!(
                "llm-pi-ai: no credential for provider route \"{}\"; pi-ai's environment \
                 discovery found no {reference}",
                self.route
            ),
        }
    }
}

/// An `llm-deepseek` row. (dsh: `llm-deepseek-api-key`'s `Config` and
/// `resolveAdapterOptions`.)
///
/// # Errors
///
/// A key Karaka's adapter can't honour, an unknown key, or a value dsh
/// refuses, said with where the row is.
pub fn deepseek(config: &Value, at: &str) -> Result<ProviderRow, String> {
    let Value::Object(map) = config else {
        return Err(format!("{at} must be a mapping"));
    };
    if map.contains_key("protocol") {
        return Err(format!(
            "{at}: llm-deepseek: protocol is not configurable; remove it and use a \
             Messages-compatible baseURL"
        ));
    }
    refuse_unhonoured(map, at, &DEEPSEEK_UNHONOURED, "DeepSeek")?;
    let map = object(config, at, &DEEPSEEK_KEYS)?;
    let thinking = match string(map, "thinking", at)?.as_deref() {
        None => None,
        Some("enabled") => Some(DeepSeekThinking::Enabled),
        Some("disabled") => Some(DeepSeekThinking::Disabled),
        Some(_) => return Err(format!("{at}: \"thinking\" must be enabled or disabled")),
    };
    let effort = match string(map, "reasoningEffort", at)?.as_deref() {
        None => None,
        Some("off") if thinking == Some(DeepSeekThinking::Disabled) => None,
        Some("off") => {
            return Err(format!(
                "{at}: llm-deepseek: reasoningEffort \"off\" needs thinking: disabled, which is \
                 how Karaka's DeepSeek profile turns reasoning off"
            ));
        }
        Some(_) if thinking == Some(DeepSeekThinking::Disabled) => {
            return Err(format!(
                "{at}: llm-deepseek: only reasoningEffort \"off\" can be configured when \
                 thinking is disabled"
            ));
        }
        Some("low") => Some(Effort::Low),
        Some("high") => Some(Effort::High),
        Some("max") => Some(Effort::Max),
        Some(_) => {
            return Err(format!(
                "{at}: \"reasoningEffort\" must be off, low, high or max"
            ));
        }
    };
    let base_url = string(map, "baseURL", at)?;
    if let Some(url) = &base_url
        && !(url.starts_with("http://") || url.starts_with("https://"))
    {
        return Err(format!(
            "{at}: llm-deepseek: Messages baseURL must be an HTTP(S) root without credentials, \
             query, or fragment"
        ));
    }
    Ok(ProviderRow {
        at: at.to_owned(),
        routes: vec![RouteRow {
            route: DEEPSEEK_ROUTE.into(),
            api_key_env: api_key_env(map, at, "DEEPSEEK_API_KEY")?,
            named: true,
            adapter: Adapter::DeepSeek { thinking },
            base_url,
            effort,
            max_tokens: positive(map, "maxTokens", at, "llm-deepseek")?
                .map(|tokens| u32::try_from(tokens).unwrap_or(u32::MAX)),
            context_window: positive(map, "defaultContextWindow", at, "llm-deepseek")?,
            models: models(map, at, "llm-deepseek", &["input", "inputModalities"])?,
        }],
    })
}

/// The keys of a pi-ai provider profile Karaka's adapters can't honour.
/// (dsh: `profile`, `llm-pi-ai/src/config.ts:323-345`.) `compat` waits
/// until a deployment needs it.
const PI_AI_UNHONOURED: [&str; 13] = [
    "modelOverrides",
    "compat",
    "defaultInput",
    "headers",
    "thinkingBudgets",
    "transport",
    "timeoutMs",
    "websocketConnectTimeoutMs",
    "streamIdleTimeoutMs",
    "maxRequestImageBytes",
    "requestImagePixelBudget",
    "requestImageMaxBytes",
    "retryPolicy",
];

const PI_AI_KEYS: [&str; 9] = [
    "apiKeyEnv",
    "displayName",
    "api",
    "baseURL",
    "models",
    "defaultContextWindow",
    "defaultMaxTokens",
    "reasoning",
    "cacheRetention",
];

/// An `llm-pi-ai` row: a route per `providers` entry. (dsh: `Config`,
/// `resolveProfiles` and `resolveRouteModels`.)
///
/// # Errors
///
/// A key the route's adapter can't honour, an API Karaka doesn't speak, a
/// route the catalog doesn't describe without its `api` or `baseURL`, or a
/// value dsh refuses, said with where the row is.
pub fn pi_ai(config: &Value, at: &str) -> Result<ProviderRow, String> {
    let map = object(config, at, &["providers"])?;
    let providers = match map.get("providers") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(providers)) => providers.clone(),
        Some(Value::Array(_)) => {
            return Err(format!(
                "{at}: llm-pi-ai: providers is now a dict keyed by provider route, not an array \
                 of profiles"
            ));
        }
        Some(_) => return Err(format!("{at}: \"providers\" must be a mapping")),
    };
    let mut routes = Vec::new();
    for (route, profile) in &providers {
        routes.push(pi_ai_route(route, profile, at)?);
    }
    Ok(ProviderRow {
        at: at.to_owned(),
        routes,
    })
}

fn pi_ai_route(route: &str, profile: &Value, at: &str) -> Result<RouteRow, String> {
    let invalid = |detail: &str| format!("{at}: llm-pi-ai: provider \"{route}\" {detail}");
    let Value::Object(map) = profile else {
        return Err(format!("{at}: provider \"{route}\" must be a mapping"));
    };
    // dsh's `rejectRemovedFields`.
    if map.contains_key("provider") {
        return Err(invalid(
            "sets \"provider\", which moved to the providers dict key",
        ));
    }
    if map.contains_key("maxRetries") || map.contains_key("maxRetryDelayMs") {
        return Err(invalid(
            "sets maxRetries or maxRetryDelayMs, which were removed; compose agent recovery \
             with dsh-llm-retry",
        ));
    }
    let place = format!("{at}: provider \"{route}\"");
    refuse_unhonoured(map, &place, &PI_AI_UNHONOURED, "pi-ai")?;
    let map = object(profile, &place, &PI_AI_KEYS)?;
    // pi-ai's catalog for the routes Karaka copies it for: their API and
    // endpoint (`providers/data/*.json`, pi-ai 1.1.0).
    let catalog = match route {
        "anthropic" => Some(("anthropic-messages", None)),
        "deepseek" => Some(("openai-completions", Some("https://api.deepseek.com"))),
        "openai" => Some(("openai-responses", Some("https://api.openai.com/v1"))),
        _ => None,
    };
    let api = match string(map, "api", &place)? {
        Some(api) => api,
        None => match catalog {
            Some((api, _)) => api.to_owned(),
            None => {
                return Err(invalid(
                    "needs an api; the installed catalog does not describe it, so set the \
                     route's api to the wire protocol its endpoint speaks",
                ));
            }
        },
    };
    let base_url = string(map, "baseURL", &place)?
        .or_else(|| catalog.and_then(|(_, url)| url).map(str::to_owned));
    let cache = match string(map, "cacheRetention", &place)?.as_deref() {
        None => None,
        Some("none") => Some(CacheMode::Off),
        Some("short") => Some(CacheMode::Short),
        Some("long") => Some(CacheMode::Long),
        Some(_) => {
            return Err(format!(
                "{place}: \"cacheRetention\" must be none, short or long"
            ));
        }
    };
    let max_tokens = positive(map, "defaultMaxTokens", &place, "llm-pi-ai")?
        .map(|tokens| u32::try_from(tokens).unwrap_or(u32::MAX));
    let adapter = match api.as_str() {
        "anthropic-messages" => Adapter::Anthropic {
            cache: cache.unwrap_or_default(),
        },
        "openai-completions" => {
            for key in ["cacheRetention", "defaultMaxTokens"] {
                if map.contains_key(key) {
                    return Err(format!(
                        "{place}: \"{key}\" is dsh's, but Karaka's OpenAI-compatible adapter \
                         can't honour it; remove it"
                    ));
                }
            }
            if base_url.is_none() {
                return Err(invalid(
                    "needs a baseURL; the installed catalog does not describe this route",
                ));
            }
            Adapter::OpenAi
        }
        other => {
            return Err(invalid(&format!(
                "uses api \"{other}\", which Karaka's adapters don't speak; they speak \
                 anthropic-messages and openai-completions"
            )));
        }
    };
    let effort = match string(map, "reasoning", &place)?.as_deref() {
        None => None,
        Some("low") => Some(Effort::Low),
        Some("medium") => Some(Effort::Medium),
        Some("high") => Some(Effort::High),
        Some("xhigh") => Some(Effort::XHigh),
        Some("max") => Some(Effort::Max),
        Some(level @ ("off" | "minimal")) => {
            return Err(format!(
                "{place}: reasoning \"{level}\" has no counterpart in Karaka's adapters, \
                 whose efforts are low, medium, high, xhigh and max"
            ));
        }
        Some(_) => {
            return Err(format!(
                "{place}: \"reasoning\" must be off, minimal, low, medium, high, xhigh or max"
            ));
        }
    };
    // pi-ai's environment discovery, when the profile names no credential
    // (`llm-pi-ai/src/index.ts:193-198`): the provider's own variable.
    let (api_key_env, named) = match string(map, "apiKeyEnv", &place)? {
        Some(_) => (api_key_env(map, &place, "")?, true),
        None => (
            match route {
                "anthropic" => "ANTHROPIC_API_KEY",
                "deepseek" => "DEEPSEEK_API_KEY",
                "openai" => "OPENAI_API_KEY",
                _ => "",
            }
            .to_owned(),
            false,
        ),
    };
    Ok(RouteRow {
        route: route.to_owned(),
        api_key_env,
        named,
        adapter,
        base_url,
        effort,
        max_tokens,
        context_window: positive(map, "defaultContextWindow", &place, "llm-pi-ai")?,
        models: models(map, &place, "llm-pi-ai", &["input"])?,
    })
}

/// Refuses a dsh key `adapter` can't honour, before the unknown-key check
/// would call it unknown.
fn refuse_unhonoured(
    map: &Map<String, Value>,
    at: &str,
    unhonoured: &[&str],
    adapter: &str,
) -> Result<(), String> {
    if let Some(key) = map.keys().find(|key| unhonoured.contains(&key.as_str())) {
        return Err(format!(
            "{at}: \"{key}\" is dsh's, but Karaka's {adapter} adapter can't honour it; remove it"
        ));
    }
    Ok(())
}

/// The row's credential reference, checked as a reference.
fn api_key_env(map: &Map<String, Value>, at: &str, default: &str) -> Result<String, String> {
    let name = string(map, "apiKeyEnv", at)?.unwrap_or_else(|| default.to_owned());
    karaka_credentials::CredentialRef::new(name.as_str())
        .map_err(|error| format!("{at}: \"apiKeyEnv\": {error}"))?;
    Ok(name)
}

/// A whole number of at least 1. (dsh: `z.number().step(1).min(1)`.)
fn positive(
    map: &Map<String, Value>,
    key: &str,
    at: &str,
    adapter: &str,
) -> Result<Option<u64>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|number| *number >= 1)
            .map(Some)
            .ok_or_else(|| format!("{at}: {adapter}: {key} must be a positive integer")),
    }
}

/// A `models` list: `id`, `contextWindow`, `maxTokens`, and what the model
/// takes, under any one of `input_keys`. pi-ai's key for that is `input` and
/// llm-deepseek's is `inputModalities`; the DeepSeek row takes both, so one
/// key works for every kind of row.
fn models(
    map: &Map<String, Value>,
    at: &str,
    adapter: &str,
    input_keys: &[&str],
) -> Result<Option<Vec<ModelEntry>>, String> {
    let Some(value) = map.get("models") else {
        return Ok(None);
    };
    let Value::Array(items) = value else {
        return Err(format!("{at}: \"models\" must be a list"));
    };
    let known_keys = [&["id", "contextWindow", "maxTokens"], input_keys].concat();
    let mut models: Vec<ModelEntry> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let place = format!("{at}: model {}", index + 1);
        let entry = object(item, &place, &known_keys)?;
        let id = string(entry, "id", &place)?
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{at}: {adapter}: catalog model ids must be non-empty"))?;
        if models.iter().any(|model| model.id == id) {
            return Err(format!(
                "{at}: {adapter}: catalog model \"{id}\" is listed more than once"
            ));
        }
        let size = |key: &str| {
            entry.get(key).map_or(Ok(None), |value| {
                value.as_u64().filter(|n| *n >= 1).map(Some).ok_or_else(|| {
                    format!(
                        "{at}: {adapter}: catalog model \"{id}\" {key} must be a positive integer"
                    )
                })
            })
        };
        let input = input(entry, input_keys)
            .map_err(|problem| format!("{at}: {adapter}: catalog model \"{id}\" {problem}"))?;
        models.push(ModelEntry {
            input,
            context_window: size("contextWindow")?,
            max_tokens: size("maxTokens")?.map(|tokens| u32::try_from(tokens).unwrap_or(u32::MAX)),
            id,
        });
    }
    Ok(Some(models))
}

/// What a model takes, under the one of `keys` its entry has.
///
/// # Errors
///
/// Two of them, or a list of anything but dsh's `text` and `image`. Whether
/// the list may be empty or repeat itself is each adapter's to say, as it is
/// in dsh.
fn input(entry: &Map<String, Value>, keys: &[&str]) -> Result<Option<Vec<Modality>>, String> {
    let mut given = keys.iter().filter_map(|key| Some((key, entry.get(*key)?)));
    let Some((key, value)) = given.next() else {
        return Ok(None);
    };
    if let Some((other, _)) = given.next() {
        return Err(format!("sets both {key} and {other}, which mean the same"));
    }
    value
        .as_array()
        .and_then(|names| {
            names
                .iter()
                .map(|name| Modality::parse(name.as_str()?))
                .collect()
        })
        .map(Some)
        .ok_or_else(|| format!("{key} must contain only \"text\" and \"image\""))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Adapter, DEEPSEEK_ROUTE, deepseek, pi_ai};
    use crate::config::Provider;
    use karaka_anthropic::DeepSeekThinking;
    use karaka_model::{Effort, Modality};

    #[test]
    fn a_deepseek_row_takes_the_keys_its_adapter_honours() {
        let row = deepseek(
            &json!({
                "apiKeyEnv": "TEAM_DEEPSEEK",
                "thinking": "enabled",
                "reasoningEffort": "max",
                "maxTokens": 393216,
                "models": [{ "id": "deepseek-pro", "contextWindow": 1000000 }],
            }),
            "plugins.yml: plugin 1 (llm-deepseek)",
        )
        .unwrap();
        let [route] = &row.routes[..] else {
            panic!("one route");
        };
        assert_eq!(route.route, DEEPSEEK_ROUTE);
        assert_eq!(route.api_key_env, "TEAM_DEEPSEEK");
        assert_eq!(route.effort, Some(Effort::Max));
        assert_eq!(route.max_tokens, Some(393216));
        assert_eq!(route.default_model(), "deepseek-pro");
        assert_eq!(
            route.adapter,
            Adapter::DeepSeek {
                thinking: Some(DeepSeekThinking::Enabled)
            }
        );
        let (Provider::DeepSeek(config), missing) = route.provider(
            &|name| (name == "TEAM_DEEPSEEK").then(|| "sk-team".to_owned()),
            &|_| None,
        ) else {
            panic!("a DeepSeek provider");
        };
        assert_eq!(missing, None);
        assert_eq!(config.api_key, "sk-team");
        assert_eq!(config.default_max_tokens, Some(393216));
        assert_eq!(config.base_url, None);
    }

    /// dsh's keys for it: `input` in a pi-ai route's entries,
    /// `inputModalities` in the DeepSeek row's.
    #[test]
    fn a_models_input_is_read_in_every_kind_of_row() {
        let both = Some(vec![Modality::Text, Modality::Image]);
        let list = |key: &str| json!([{ "id": "a", key: ["text", "image"] }, { "id": "b" }]);
        for key in ["input", "inputModalities"] {
            let row = deepseek(&json!({ "models": list(key) }), "at").unwrap();
            let models = row.routes[0].models.as_ref().unwrap();
            assert_eq!((&models[0].input, &models[1].input), (&both, &None));
        }
        let row = pi_ai(
            &json!({ "providers": {
                "anthropic": { "models": list("input") },
                "openai": { "api": "openai-completions", "models": list("input") },
            } }),
            "at",
        )
        .unwrap();
        for route in &row.routes {
            let models = route.models.as_ref().unwrap();
            assert_eq!((&models[0].input, &models[1].input), (&both, &None));
        }
    }

    #[test]
    fn a_models_input_that_isnt_dshs_is_refused() {
        let refused = |entry: Value| deepseek(&json!({ "models": [entry] }), "at").unwrap_err();
        for input in [json!(["audio"]), json!("image"), json!([1]), json!(null)] {
            assert_eq!(
                refused(json!({ "id": "a", "input": input })),
                "at: llm-deepseek: catalog model \"a\" input must contain only \"text\" and \"image\""
            );
        }
        assert_eq!(
            refused(json!({ "id": "a", "input": ["text"], "inputModalities": ["text"] })),
            "at: llm-deepseek: catalog model \"a\" sets both input and inputModalities, which mean the same"
        );
        // pi-ai has no such key.
        let error = pi_ai(
            &json!({ "providers": { "anthropic": {
                "models": [{ "id": "a", "inputModalities": ["text"] }] } } }),
            "at",
        )
        .unwrap_err();
        assert!(error.contains("unknown key \"inputModalities\""), "{error}");
    }

    #[test]
    fn a_deepseek_row_without_a_key_still_registers_and_says_why() {
        let row = deepseek(&json!({}), "at").unwrap();
        let route = &row.routes[0];
        assert_eq!(route.api_key_env, "DEEPSEEK_API_KEY");
        assert_eq!(route.default_model(), "deepseek-flash");
        let (Provider::DeepSeek(config), missing) = route.provider(&|_| None, &|name| {
            (name == "DEEPSEEK_BASE_URL").then(|| "http://127.0.0.1:1/anthropic".to_owned())
        }) else {
            panic!("a DeepSeek provider");
        };
        assert_eq!(
            missing.as_deref(),
            Some(
                "llm-deepseek: no API key for provider route \"deepseek-official\"; store \
                 DEEPSEEK_API_KEY through the credentials service (the store \
                 $DSH_HOME/.credentials.yaml), or export DEEPSEEK_API_KEY in the launching \
                 environment"
            )
        );
        // dsh's fallback to the variable when the row names no endpoint.
        assert_eq!(
            config.base_url.as_deref(),
            Some("http://127.0.0.1:1/anthropic")
        );
    }

    #[test]
    fn a_pi_ai_row_registers_a_route_per_provider_entry() {
        let row = pi_ai(
            &json!({ "providers": {
                "anthropic": {
                    "apiKeyEnv": "ANTHROPIC_API_KEY",
                    "reasoning": "medium",
                    "models": [{ "id": "claude-haiku-5-5", "contextWindow": 1000000, "maxTokens": 128000 }],
                },
                "local": { "api": "openai-completions", "baseURL": "http://127.0.0.1:11434/v1",
                           "models": [{ "id": "qwen" }] },
            } }),
            "at",
        )
        .unwrap();
        let [anthropic, local] = &row.routes[..] else {
            panic!("two routes");
        };
        assert_eq!(anthropic.route, "anthropic");
        assert_eq!(anthropic.effort, Some(Effort::Medium));
        assert_eq!(anthropic.default_model(), "claude-haiku-5-5");
        let (Provider::Anthropic(config), missing) =
            anthropic.provider(&|_| Some("sk-a".into()), &|_| None)
        else {
            panic!("an Anthropic provider");
        };
        assert_eq!((config.api_key.as_str(), missing), ("sk-a", None));
        assert_eq!(config.models.as_ref().unwrap()[0].max_tokens, Some(128000));
        // An OpenAI-compatible route that names no key needs none.
        let (Provider::OpenAi(config), missing) = local.provider(&|_| None, &|_| None) else {
            panic!("an OpenAI-compatible provider");
        };
        assert_eq!(missing, None);
        assert_eq!(config.api_key, None);
        assert_eq!(config.base_url, "http://127.0.0.1:11434/v1");
        // A named key nothing supplies: registered, refused per call.
        let (_, missing) = anthropic.provider(&|_| None, &|_| None);
        assert!(
            missing
                .unwrap()
                .starts_with("llm-pi-ai: no credential for provider route \"anthropic\"; its profile resolves ANTHROPIC_API_KEY, which is not set")
        );
        // pi-ai's catalog gives `deepseek` its API and endpoint.
        let row = pi_ai(&json!({ "providers": { "deepseek": {} } }), "at").unwrap();
        assert_eq!(row.routes[0].adapter, Adapter::OpenAi);
        assert_eq!(
            row.routes[0].base_url.as_deref(),
            Some("https://api.deepseek.com")
        );
        assert_eq!(row.routes[0].default_model(), "deepseek-flash");
    }

    #[test]
    fn a_pi_ai_row_refuses_what_karaka_cant_honour_or_dsh_refuses() {
        for (providers, message) in [
            (
                json!({ "openai": {} }),
                "at: llm-pi-ai: provider \"openai\" uses api \"openai-responses\", which Karaka's adapters don't speak; they speak anthropic-messages and openai-completions",
            ),
            (
                json!({ "team": { "baseURL": "https://x" } }),
                "at: llm-pi-ai: provider \"team\" needs an api; the installed catalog does not describe it, so set the route's api to the wire protocol its endpoint speaks",
            ),
            (
                json!({ "team": { "api": "openai-completions" } }),
                "at: llm-pi-ai: provider \"team\" needs a baseURL; the installed catalog does not describe this route",
            ),
            (
                json!({ "anthropic": { "compat": {} } }),
                "at: provider \"anthropic\": \"compat\" is dsh's, but Karaka's pi-ai adapter can't honour it; remove it",
            ),
            (
                json!({ "anthropic": { "maxRetries": 3 } }),
                "at: llm-pi-ai: provider \"anthropic\" sets maxRetries or maxRetryDelayMs, which were removed; compose agent recovery with dsh-llm-retry",
            ),
            (
                json!({ "anthropic": { "reasoning": "off" } }),
                "at: provider \"anthropic\": reasoning \"off\" has no counterpart in Karaka's adapters, whose efforts are low, medium, high, xhigh and max",
            ),
            (
                json!({ "deepseek": { "cacheRetention": "long" } }),
                "at: provider \"deepseek\": \"cacheRetention\" is dsh's, but Karaka's OpenAI-compatible adapter can't honour it; remove it",
            ),
        ] {
            assert_eq!(
                pi_ai(&json!({ "providers": providers }), "at").unwrap_err(),
                message,
                "{providers}"
            );
        }
        assert_eq!(
            pi_ai(&json!({ "providers": [] }), "at").unwrap_err(),
            "at: llm-pi-ai: providers is now a dict keyed by provider route, not an array of profiles"
        );
    }

    #[test]
    fn a_deepseek_row_refuses_what_its_adapter_cant_honour_or_dsh_refuses() {
        for (config, message) in [
            (
                json!({ "maxImagesPerRequest": 4 }),
                "at: \"maxImagesPerRequest\" is dsh's, but Karaka's DeepSeek adapter can't honour it; remove it",
            ),
            (
                json!({ "colour": "blue" }),
                "at: unknown key \"colour\"; it may have apiKeyEnv, baseURL, thinking, reasoningEffort, maxTokens, defaultContextWindow, models",
            ),
            (
                json!({ "thinking": "disabled", "reasoningEffort": "high" }),
                "at: llm-deepseek: only reasoningEffort \"off\" can be configured when thinking is disabled",
            ),
            (
                json!({ "maxTokens": 0 }),
                "at: llm-deepseek: maxTokens must be a positive integer",
            ),
            (
                json!({ "baseURL": "ftp://x" }),
                "at: llm-deepseek: Messages baseURL must be an HTTP(S) root without credentials, query, or fragment",
            ),
            (
                json!({ "apiKeyEnv": "9X" }),
                "at: \"apiKeyEnv\": credential ref \"9X\" must match /^[A-Za-z_][A-Za-z0-9_]*$/",
            ),
            (
                json!({ "models": [{ "id": "a" }, { "id": "a" }] }),
                "at: llm-deepseek: catalog model \"a\" is listed more than once",
            ),
        ] {
            assert_eq!(deepseek(&config, "at").unwrap_err(), message, "{config}");
        }
        let off = deepseek(
            &json!({ "thinking": "disabled", "reasoningEffort": "off" }),
            "at",
        )
        .unwrap();
        assert_eq!(off.routes[0].effort, None);
    }
}
