//! The model seam: the provider-neutral shape of a conversation, the
//! [`Model`] trait every model provider implements, and the
//! [`ModelRegistry`] port where providers register their models by route.
//!
//! Provider crates translate these types to and from their own wire format.
//! Nothing outside a provider crate ever sees that format.

mod assembler;
mod catalog;
mod credential;
mod images;
mod info;
mod message;
mod model;
mod plugin;
mod registry;
mod retry;
mod retry_after;
mod wording;

pub use assembler::BlockAssembler;
pub use catalog::{
    DEFAULT_CONTEXT_WINDOW, InstalledModel, Modality, ModelEntry, RouteModels, installed_catalog,
};
pub use credential::MissingCredential;
pub use images::{IMAGE_UNAVAILABLE, IMAGE_UNREADABLE};
pub use info::{
    INVALID_MODEL_CONTEXT, INVALID_MODEL_MAX_TOKENS, ModelInfo, ModelInfoError, NO_ADAPTER,
    UNKNOWN_MODEL, resolve_model_info,
};
pub use message::{Block, Image, InlineImage, Message, Origin, Replay, Role, ToolCall, ToolResult};
pub use model::{
    BlockType, Effort, ErrorKind, Event, EventStream, FinishReason, Model, ModelError, Refusal,
    Request, RequestPurpose, Response, ToolSchema, Usage, complete, stream_of,
};
pub use plugin::ModelsPlugin;
pub use registry::{ModelRegistry, RegistryError};
pub use retry::{
    Backoff, BackoffConfig, DEFAULT_RETRYABLE_CODES, MAX_DELAY_MS, RetryMode, RetryPolicy,
    RetryPolicyConfig, RetryPolicyError,
};
// Helpers for provider crates, which all read failures the same way.
pub use retry_after::parse_retry_after;
pub use wording::{is_context_overflow, is_out_of_quota};
