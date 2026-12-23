//! What a route knows about one of its models: its context window, the
//! output limit it sends when a request names none, and whether it reads
//! images. (dsh:
//! `LlmResolvedModelInfo`, `llm/src/types.ts:428-439`, each adapter's
//! `resolveModel`, and the checks `normalizeModelInfo` makes,
//! `llm/src/index.ts:774-836`.)
//!
//! dsh's result also names the model and carries its reasoning levels and
//! how it takes a changed system prompt or tool list. Karaka reads none of
//! those yet; they are in open ends.

use std::error::Error;
use std::fmt;

use crate::Model;

/// dsh's code for a model its route doesn't serve (`llm-pi-ai/src/
/// adapter.ts:279`).
pub const UNKNOWN_MODEL: &str = "UNKNOWN_MODEL";

/// dsh's code for a route nothing is registered under
/// (`llm/src/index.ts:1018`).
pub const NO_ADAPTER: &str = "NO_ADAPTER";

/// dsh's code for a context window that isn't a positive whole number
/// (`llm/src/index.ts:798`).
pub const INVALID_MODEL_CONTEXT: &str = "INVALID_MODEL_CONTEXT";

/// dsh's code for a default output limit that isn't a positive whole
/// number (`llm/src/index.ts:825`).
pub const INVALID_MODEL_MAX_TOKENS: &str = "INVALID_MODEL_MAX_TOKENS";

/// One model's facts, as its route states them. A number is `None` when the
/// route doesn't say, as dsh's base adapter says neither (`llm/src/
/// index.ts:273-279`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelInfo {
    /// The most tokens a request and its answer may hold together. (dsh:
    /// `context.contextWindow`.)
    pub context_window: Option<u64>,
    /// The output limit a request that names none is sent with. Only a
    /// limit the route chose to send counts; the most a model can write
    /// isn't one. (dsh: `defaultMaxTokens`, which `prepareCall` writes into
    /// the request and marks as the adapter's in `adapterDefaults`.)
    pub default_max_tokens: Option<u32>,
    /// Whether the model reads images. A route that doesn't say is taken to
    /// mean no. (dsh: `inputModalities`, whose default is text alone:
    /// `DEFAULT_INPUT`, `llm-pi-ai/src/config.ts:80`.)
    pub reads_images: bool,
}

/// Why a route couldn't describe a model. dsh throws an `LlmError` with a
/// message and a code; a turn that meets one ends with both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfoError {
    pub message: String,
    /// dsh's code, such as [`UNKNOWN_MODEL`].
    pub code: &'static str,
}

impl ModelInfoError {
    pub fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

impl fmt::Display for ModelInfoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for ModelInfoError {}

/// `model`'s facts about `id`, checked as dsh checks an adapter's answer:
/// a context window or default output limit of 0 is refused, in dsh's
/// words. `route` is the route `model` is registered under, which dsh's
/// messages name as the provider. (dsh: `normalizeModelInfo`.)
pub fn resolve_model_info(
    model: &dyn Model,
    route: &str,
    id: &str,
) -> Result<ModelInfo, ModelInfoError> {
    let info = model.model_info(id)?;
    if info.context_window == Some(0) {
        return Err(ModelInfoError::new(
            format!(
                "adapter returned invalid context metadata for provider \"{route}\" model \"{id}\""
            ),
            INVALID_MODEL_CONTEXT,
        ));
    }
    if info.default_max_tokens == Some(0) {
        return Err(ModelInfoError::new(
            format!(
                "adapter returned invalid default maxTokens for provider \"{route}\" model \"{id}\""
            ),
            INVALID_MODEL_MAX_TOKENS,
        ));
    }
    Ok(info)
}
