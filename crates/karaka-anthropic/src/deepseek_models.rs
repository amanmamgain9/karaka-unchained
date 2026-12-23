//! DeepSeek's model catalog, and what it says about a model. (dsh:
//! `llm-deepseek/src/models.ts`, `model-info.ts:61-100`, the catalog
//! checks in `resolveModels`, `config.ts:123-190`, and `defaults.ts:6`.)
//!
//! Unlike a pi-ai route, the DeepSeek profile serves any model: one the
//! catalog doesn't list gets the profile's default window, as dsh treats an
//! "uncatalogued endpoint" (`model-info.ts:68-73`). Every model has a
//! default output limit: the listed model's own, or the profile's.
//!
//! A model reads images only if its entry says so, and an uncatalogued one
//! doesn't: "declaring an unverified image capability would let the host
//! persist input that the endpoint may reject on every later turn".

use karaka_model::{Modality, ModelEntry, ModelInfo};

/// dsh's window for a model the catalog doesn't size (`defaults.ts:6`).
pub const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;

/// The models DeepSeek's profile knows, each with its window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepSeekModels {
    models: Vec<ModelEntry>,
    default_context_window: u64,
}

impl Default for DeepSeekModels {
    /// dsh's catalog, `deepseek-flash`, which reads images, and
    /// `deepseek-v4-pro`, which doesn't, both sized at the default window
    /// (`models.ts:6-21`).
    fn default() -> Self {
        let model = |id: &str, input: &[Modality]| ModelEntry {
            id: id.into(),
            context_window: Some(DEFAULT_CONTEXT_WINDOW),
            max_tokens: None,
            input: Some(input.to_vec()),
        };
        Self {
            models: vec![
                model("deepseek-flash", &[Modality::Text, Modality::Image]),
                model("deepseek-v4-pro", &[Modality::Text]),
            ],
            default_context_window: DEFAULT_CONTEXT_WINDOW,
        }
    }
}

impl DeepSeekModels {
    /// The catalog `models` lists, or dsh's when it is `None`, with
    /// `default_context_window` for the models it doesn't size. An empty
    /// list is a catalog of none, as in dsh (`models ?? DEFAULT_MODELS`).
    ///
    /// # Errors
    ///
    /// dsh's messages (`config.ts:127-176` and `224-227`): an empty or
    /// repeated id, a window or limit of 0, or an `input` that is empty or
    /// repeats itself. dsh calls that field `inputModalities` here.
    pub fn resolve(
        models: Option<&[ModelEntry]>,
        default_context_window: Option<u64>,
    ) -> Result<Self, String> {
        let default = Self::default();
        if default_context_window == Some(0) {
            return Err("llm-deepseek: defaultContextWindow must be a positive integer".into());
        }
        let models = match models {
            None => default.models,
            Some(models) => {
                let mut seen: Vec<&str> = Vec::with_capacity(models.len());
                for model in models {
                    if model.id.is_empty() {
                        return Err("llm-deepseek: catalog model ids must be non-empty".into());
                    }
                    if model.context_window == Some(0) {
                        return Err(format!(
                            "llm-deepseek: catalog model \"{}\" contextWindow must be a positive integer",
                            model.id
                        ));
                    }
                    if model.max_tokens == Some(0) {
                        return Err(format!(
                            "llm-deepseek: catalog model \"{}\" maxTokens must be a positive integer",
                            model.id
                        ));
                    }
                    let input = model.input.as_deref().unwrap_or(&[Modality::Text]);
                    if input.is_empty() {
                        return Err(format!(
                            "llm-deepseek: catalog model \"{}\" inputModalities must not be empty",
                            model.id
                        ));
                    }
                    if (1..input.len()).any(|at| input[..at].contains(&input[at])) {
                        return Err(format!(
                            "llm-deepseek: catalog model \"{}\" inputModalities must not contain duplicates",
                            model.id
                        ));
                    }
                    if seen.contains(&model.id.as_str()) {
                        return Err(format!(
                            "llm-deepseek: duplicate catalog model \"{}\"",
                            model.id
                        ));
                    }
                    seen.push(&model.id);
                }
                models.to_vec()
            }
        };
        Ok(Self {
            models,
            default_context_window: default_context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW),
        })
    }

    /// `model`'s window, its default output limit, where `max_tokens` is the
    /// profile's, and whether it reads images. (dsh: `modelInfo`, `model-info.ts:61-81`.)
    pub fn model_info(&self, model: &str, max_tokens: u32) -> ModelInfo {
        let listed = self.models.iter().find(|entry| entry.id == model);
        ModelInfo {
            context_window: Some(
                listed
                    .and_then(|entry| entry.context_window)
                    .unwrap_or(self.default_context_window),
            ),
            default_max_tokens: Some(
                listed
                    .and_then(|entry| entry.max_tokens)
                    .unwrap_or(max_tokens),
            ),
            reads_images: listed.and_then(ModelEntry::reads_images).unwrap_or(false),
        }
    }

    /// A listed model's own output limit, which the profile sends when a
    /// request names none.
    pub fn max_tokens(&self, model: &str) -> Option<u32> {
        self.models
            .iter()
            .find(|entry| entry.id == model)
            .and_then(|entry| entry.max_tokens)
    }
}

#[cfg(test)]
mod tests {
    use karaka_model::{Modality, ModelEntry, ModelInfo};

    use super::{DEFAULT_CONTEXT_WINDOW, DeepSeekModels};

    #[test]
    fn every_model_has_a_window_and_a_limit() {
        let models = DeepSeekModels::default();
        for model in ["deepseek-flash", "deepseek-v4-pro", "deepseek-chat"] {
            assert_eq!(
                models.model_info(model, 256_000),
                ModelInfo {
                    context_window: Some(DEFAULT_CONTEXT_WINDOW),
                    default_max_tokens: Some(256_000),
                    reads_images: model == "deepseek-flash",
                },
                "{model}"
            );
        }
    }

    #[test]
    fn a_listed_catalog_replaces_dshs() {
        let listed = [ModelEntry {
            id: "deepseek-small".into(),
            context_window: Some(64_000),
            max_tokens: Some(8_000),
            input: None,
        }];
        let models = DeepSeekModels::resolve(Some(&listed), Some(128_000)).unwrap();
        assert_eq!(
            models.model_info("deepseek-small", 256_000),
            ModelInfo {
                context_window: Some(64_000),
                default_max_tokens: Some(8_000),
                reads_images: false,
            }
        );
        assert_eq!(models.max_tokens("deepseek-small"), Some(8_000));
        // dsh's own models are now uncatalogued.
        let flash = models.model_info("deepseek-flash", 256_000);
        assert_eq!(flash.context_window, Some(128_000));
        assert!(!flash.reads_images);
        assert_eq!(models.max_tokens("deepseek-flash"), None);
    }

    #[test]
    fn a_listed_model_reads_images_if_its_input_says_so() {
        use Modality::{Image, Text};
        for (input, reads) in [
            (None, false),
            (Some(vec![Text]), false),
            (Some(vec![Image]), true),
            (Some(vec![Text, Image]), true),
        ] {
            let listed = [ModelEntry {
                input: input.clone(),
                ..ModelEntry::new("deepseek-flash")
            }];
            let models = DeepSeekModels::resolve(Some(&listed), None).unwrap();
            let info = models.model_info("deepseek-flash", 1);
            assert_eq!(info.reads_images, reads, "{input:?}");
        }
    }

    #[test]
    fn a_bad_catalog_is_refused_in_dshs_words() {
        let refused =
            |listed: &[ModelEntry]| DeepSeekModels::resolve(Some(listed), None).unwrap_err();
        assert_eq!(
            refused(&[ModelEntry::new("")]),
            "llm-deepseek: catalog model ids must be non-empty"
        );
        let mut zero = ModelEntry::new("a");
        zero.context_window = Some(0);
        assert_eq!(
            refused(&[zero]),
            "llm-deepseek: catalog model \"a\" contextWindow must be a positive integer"
        );
        let mut zero = ModelEntry::new("a");
        zero.max_tokens = Some(0);
        assert_eq!(
            refused(&[zero]),
            "llm-deepseek: catalog model \"a\" maxTokens must be a positive integer"
        );
        assert_eq!(
            refused(&[ModelEntry::new("a"), ModelEntry::new("a")]),
            "llm-deepseek: duplicate catalog model \"a\""
        );
        let with_input = |input: &[Modality]| ModelEntry {
            input: Some(input.to_vec()),
            ..ModelEntry::new("a")
        };
        assert_eq!(
            refused(&[with_input(&[])]),
            "llm-deepseek: catalog model \"a\" inputModalities must not be empty"
        );
        assert_eq!(
            refused(&[with_input(&[Modality::Image, Modality::Image])]),
            "llm-deepseek: catalog model \"a\" inputModalities must not contain duplicates"
        );
        assert_eq!(
            DeepSeekModels::resolve(None, Some(0)).unwrap_err(),
            "llm-deepseek: defaultContextWindow must be a positive integer"
        );
    }
}
