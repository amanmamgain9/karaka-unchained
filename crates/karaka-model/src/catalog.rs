//! A route's models, as dsh v4's `llm-pi-ai` serves them: the models its
//! config lists, or else the catalog pi-ai installs for a route of that
//! name. (dsh: `resolveRouteModels`, `llm-pi-ai/src/catalog.ts:857-986`,
//! and `modelOf` and `modelInfo`, `llm-pi-ai/src/adapter.ts:272-341`.)
//!
//! Karaka's Anthropic profile and its OpenAI-compatible provider play
//! pi-ai's part, so both read their models this way. DeepSeek's own
//! profile follows `llm-deepseek` instead, in the Anthropic crate.
//!
//! # Where a window comes from
//!
//! - A listed model's own `context_window`; else
//! - the installed catalog's window for that id, if the route has one; else
//! - the route's default, 262,144 unless set (`config.ts:65`): "a guess by
//!   construction", as dsh says.
//!
//! A route that lists no models serves its installed catalog unchanged. A
//! route with neither is refused when it is set up, and a model the route
//! doesn't serve is refused when a request names it.
//!
//! # The output limit
//!
//! Only a `max_tokens` the config lists for a model is a request default
//! (`configuredMaxTokens`). The catalog's limit is the most the model can
//! write, and dsh keeps it out of requests.
//!
//! # The installed catalog
//!
//! dsh v4 locks pi-ai 1.1.0 (`pnpm-workspace.yaml:67`, with its patch,
//! `pnpm-lock.yaml:13`). Its chat models for the three routes Karaka's
//! providers are most often named are copied below; pi-ai's other
//! providers' catalogs aren't (open ends). Only the window is kept, since
//! nothing else here reads the catalog.

use crate::info::{ModelInfo, ModelInfoError, UNKNOWN_MODEL};

/// The window for a listed model that neither its entry nor the installed
/// catalog sizes. (dsh: `DEFAULT_CONTEXT_WINDOW`, `llm-pi-ai/src/
/// config.ts:65`.)
pub const DEFAULT_CONTEXT_WINDOW: u64 = 262_144;

/// A model a route's config lists. (dsh: `PiAiModelProfile`'s `id`,
/// `contextWindow` and `maxTokens`; its other fields aren't ported.)
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct ModelEntry {
    /// The model's id at its provider.
    pub id: String,
    /// Its window, when the installed catalog's is wrong or missing.
    #[cfg_attr(feature = "serde", serde(default))]
    pub context_window: Option<u64>,
    /// The output limit sent when a request names none.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_tokens: Option<u32>,
}

impl ModelEntry {
    /// An entry with only an id, sized by the catalog or the route.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            context_window: None,
            max_tokens: None,
        }
    }
}

/// One route's models, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteModels {
    route: String,
    models: Vec<RouteModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RouteModel {
    id: String,
    context_window: u64,
    max_tokens: Option<u32>,
}

impl RouteModels {
    /// The models `route` serves: those `configured` lists, each sized as
    /// the module docs say, or the installed catalog's when it lists none.
    ///
    /// # Errors
    ///
    /// In dsh's words, after `llm-pi-ai: provider "<route>" `: an empty or
    /// repeated id, a window or limit of 0, or a route with no models at
    /// all.
    pub fn resolve(
        route: &str,
        configured: &[ModelEntry],
        default_context_window: Option<u64>,
    ) -> Result<Self, String> {
        let invalid = |detail: String| format!("llm-pi-ai: provider \"{route}\" {detail}");
        let installed = installed_catalog(route).unwrap_or(&[]);
        let installed_window = |id: &str| {
            installed
                .iter()
                .find(|(model, _)| *model == id)
                .map(|&(_, window)| window)
        };
        let entries: Vec<ModelEntry> = if configured.is_empty() {
            installed
                .iter()
                .map(|(id, _)| ModelEntry::new(*id))
                .collect()
        } else {
            configured.to_vec()
        };
        if entries.is_empty() {
            return Err(invalid(
                "resolves no models; the installed catalog does not describe this route, so its models must be listed in configuration".into(),
            ));
        }
        let mut models: Vec<RouteModel> = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.id.is_empty() {
                return Err(invalid("has a model with an empty id".into()));
            }
            if models.iter().any(|model| model.id == entry.id) {
                return Err(invalid(format!(
                    "lists model \"{}\" more than once",
                    entry.id
                )));
            }
            let context_window = entry
                .context_window
                .or_else(|| installed_window(&entry.id))
                .unwrap_or(default_context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW));
            if context_window == 0 {
                return Err(invalid(format!(
                    "model \"{}\" contextWindow must be a positive integer",
                    entry.id
                )));
            }
            if entry.max_tokens == Some(0) {
                return Err(invalid(format!(
                    "model \"{}\" maxTokens must be a positive integer",
                    entry.id
                )));
            }
            models.push(RouteModel {
                id: entry.id,
                context_window,
                max_tokens: entry.max_tokens,
            });
        }
        Ok(Self {
            route: route.to_owned(),
            models,
        })
    }

    /// The route these models are served under.
    pub fn route(&self) -> &str {
        &self.route
    }

    /// `model`'s window and listed output limit. (dsh: `modelInfo`,
    /// `adapter.ts:325-341`.)
    ///
    /// # Errors
    ///
    /// `pi-ai provider "<route>" has no configured model "<model>"`
    /// ([`UNKNOWN_MODEL`]) when the route doesn't serve it (`modelOf`,
    /// `adapter.ts:272-281`).
    pub fn model_info(&self, model: &str) -> Result<ModelInfo, ModelInfoError> {
        let found = self
            .models
            .iter()
            .find(|entry| entry.id == model)
            .ok_or_else(|| {
                ModelInfoError::new(
                    format!(
                        "pi-ai provider \"{}\" has no configured model \"{model}\"",
                        self.route
                    ),
                    UNKNOWN_MODEL,
                )
            })?;
        Ok(ModelInfo {
            context_window: Some(found.context_window),
            default_max_tokens: found.max_tokens,
        })
    }

    /// A listed model's output limit, which its provider sends when a
    /// request names none.
    pub fn max_tokens(&self, model: &str) -> Option<u32> {
        self.models
            .iter()
            .find(|entry| entry.id == model)
            .and_then(|entry| entry.max_tokens)
    }
}

/// The chat models pi-ai 1.1.0 installs for `route`, with their windows,
/// if it installs any of the ones copied here. (dsh: `catalogModels`,
/// `catalog.ts:217-221`.)
pub fn installed_catalog(route: &str) -> Option<&'static [(&'static str, u64)]> {
    match route {
        "anthropic" => Some(ANTHROPIC),
        "deepseek" => Some(DEEPSEEK),
        "openai" => Some(OPENAI),
        _ => None,
    }
}

/// `providers/data/anthropic.json`, its chat models.
const ANTHROPIC: &[(&str, u64)] = &[
    ("claude-fable-5", 1_000_000),
    ("claude-fable-5-1", 1_000_000),
    ("claude-haiku-4-5", 200_000),
    ("claude-haiku-4-5-20251001", 200_000),
    ("claude-haiku-5-5", 1_000_000),
    ("claude-opus-4-5", 200_000),
    ("claude-opus-4-5-20251101", 200_000),
    ("claude-opus-4-6", 1_000_000),
    ("claude-opus-4-7", 1_000_000),
    ("claude-opus-4-8", 1_000_000),
    ("claude-opus-5", 1_000_000),
    ("claude-opus-5-5", 1_000_000),
    ("claude-sonnet-4-5", 1_000_000),
    ("claude-sonnet-4-5-20250929", 1_000_000),
    ("claude-sonnet-4-6", 1_000_000),
    ("claude-sonnet-5", 1_000_000),
    ("claude-sonnet-5-5", 1_000_000),
];

/// `providers/data/deepseek.json`, its chat models.
const DEEPSEEK: &[(&str, u64)] = &[
    ("deepseek-flash", 1_000_000),
    ("deepseek-v4-pro", 1_000_000),
];

/// `providers/data/openai.json`, its chat models.
const OPENAI: &[(&str, u64)] = &[
    ("gpt-4", 8_192),
    ("gpt-4-turbo", 128_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-4.1-mini", 1_047_576),
    ("gpt-4.1-nano", 1_047_576),
    ("gpt-4o", 128_000),
    ("gpt-4o-2024-05-13", 128_000),
    ("gpt-4o-2024-08-06", 128_000),
    ("gpt-4o-2024-11-20", 128_000),
    ("gpt-4o-mini", 128_000),
    ("gpt-5", 400_000),
    ("gpt-5-chat-latest", 128_000),
    ("gpt-5-mini", 400_000),
    ("gpt-5-nano", 400_000),
    ("gpt-5-pro", 400_000),
    ("gpt-5.1", 400_000),
    ("gpt-5.2", 400_000),
    ("gpt-5.2-chat-latest", 128_000),
    ("gpt-5.2-pro", 400_000),
    ("gpt-5.3-chat-latest", 128_000),
    ("gpt-5.3-codex", 400_000),
    ("gpt-5.3-codex-spark", 128_000),
    ("gpt-5.4", 272_000),
    ("gpt-5.4-mini", 400_000),
    ("gpt-5.4-nano", 400_000),
    ("gpt-5.4-pro", 1_050_000),
    ("gpt-5.5", 272_000),
    ("gpt-5.5-pro", 1_050_000),
    ("gpt-5.6-luna", 272_000),
    ("gpt-5.6-sol", 272_000),
    ("gpt-5.6-terra", 272_000),
    ("gpt-6-astra", 272_000),
    ("gpt-6-luna", 272_000),
    ("gpt-6-sol", 272_000),
    ("gpt-6.1-sol", 272_000),
    ("gpt-daybreak-blue-latest", 1_050_000),
    ("gpt-daybreak-red-latest", 400_000),
    ("gpt-realtime-2.1", 128_000),
    ("o1", 200_000),
    ("o1-pro", 200_000),
    ("o3", 200_000),
    ("o3-mini", 200_000),
    ("o3-pro", 200_000),
    ("o4-mini", 200_000),
];
#[cfg(test)]
mod tests {
    use super::{DEFAULT_CONTEXT_WINDOW, ModelEntry, RouteModels};
    use crate::{ModelInfo, UNKNOWN_MODEL};

    #[test]
    fn a_route_with_no_list_serves_its_installed_catalog() {
        let models = RouteModels::resolve("anthropic", &[], None).unwrap();
        assert_eq!(
            models.model_info("claude-opus-5-5").unwrap(),
            ModelInfo {
                context_window: Some(1_000_000),
                default_max_tokens: None,
            }
        );
        assert_eq!(
            models
                .model_info("claude-haiku-4-5")
                .unwrap()
                .context_window,
            Some(200_000)
        );
        let unknown = models.model_info("claude-next").unwrap_err();
        assert_eq!(
            unknown.message,
            "pi-ai provider \"anthropic\" has no configured model \"claude-next\""
        );
        assert_eq!(unknown.code, UNKNOWN_MODEL);
    }

    #[test]
    fn a_listed_model_is_sized_by_its_entry_then_the_catalog_then_the_route() {
        let listed = [
            ModelEntry {
                id: "gpt-5".into(),
                context_window: None,
                max_tokens: Some(4096),
            },
            ModelEntry {
                id: "gpt-4".into(),
                context_window: Some(9000),
                max_tokens: None,
            },
            ModelEntry::new("llama"),
        ];
        let models = RouteModels::resolve("openai", &listed, None).unwrap();
        assert_eq!(
            models.model_info("gpt-5").unwrap(),
            ModelInfo {
                context_window: Some(400_000),
                default_max_tokens: Some(4096),
            }
        );
        assert_eq!(models.max_tokens("gpt-5"), Some(4096));
        assert_eq!(
            models.model_info("gpt-4").unwrap().context_window,
            Some(9000)
        );
        assert_eq!(
            models.model_info("llama").unwrap().context_window,
            Some(DEFAULT_CONTEXT_WINDOW)
        );
        // A list replaces the catalog.
        assert!(models.model_info("gpt-4o").is_err());
        let ollama =
            RouteModels::resolve("ollama", &[ModelEntry::new("llama")], Some(8192)).unwrap();
        assert_eq!(
            ollama.model_info("llama").unwrap().context_window,
            Some(8192)
        );
    }

    #[test]
    fn a_route_that_cant_serve_is_refused_in_dshs_words() {
        let refused = |route: &str, listed: &[ModelEntry]| {
            RouteModels::resolve(route, listed, None).unwrap_err()
        };
        assert_eq!(
            refused("ollama", &[]),
            "llm-pi-ai: provider \"ollama\" resolves no models; the installed catalog does not describe this route, so its models must be listed in configuration"
        );
        assert_eq!(
            refused("ollama", &[ModelEntry::new("")]),
            "llm-pi-ai: provider \"ollama\" has a model with an empty id"
        );
        assert_eq!(
            refused("ollama", &[ModelEntry::new("a"), ModelEntry::new("a")]),
            "llm-pi-ai: provider \"ollama\" lists model \"a\" more than once"
        );
        let mut zero = ModelEntry::new("a");
        zero.context_window = Some(0);
        assert_eq!(
            refused("ollama", &[zero]),
            "llm-pi-ai: provider \"ollama\" model \"a\" contextWindow must be a positive integer"
        );
        let mut zero = ModelEntry::new("a");
        zero.max_tokens = Some(0);
        assert_eq!(
            refused("ollama", &[zero]),
            "llm-pi-ai: provider \"ollama\" model \"a\" maxTokens must be a positive integer"
        );
    }
}
