//! dsh's basic compaction backend (`@deepseek-ai/dsh-compaction-basic`,
//! `packages/compaction/compaction-basic`): when a session's history is
//! near its model's window, it replaces the oldest span of the surface
//! with one summary the model writes, keeping a recent tail verbatim and
//! never splitting a tool call from its result.
//!
//! - [`config`]: the row's config, and each model's policy scaled to its
//!   window.
//! - [`region`](select_compactable_range): which range, and the one
//!   transaction that compacts it, bracketed by `compaction/start` and
//!   `compaction/end`.
//! - [`summarizer`](summarize_with_model): the model call, and the
//!   checkpoint's framing.
//! - [`BasicCompactionEngine`]: `compact_if_needed` and `compact_region`,
//!   the `dyn CompactionEngine` port [`CompactionBasicPlugin`] provides.
//!
//! - [`CompactionBasicPlugin`]'s automatic triggers (`auto`): pressure
//!   before each step, and recovery from a context overflow.
//!
//! With a [`ToolResultPruner`](karaka_compaction_tool_result_pruner::ToolResultPruner)
//! (`with_tool_result_pruner`), oversized tool results are pruned before any
//! summary. `compactNow` comes with `/compact`.

mod auto;
pub mod config;
mod engine;
mod plugin;
mod region;
mod summarizer;

pub use auto::{Level, Log};
pub use config::{
    CompactSpec, ModelPolicy, ResolvedConfig, Retention, Target, TargetPolicy,
    TargetPressureConfigError, resolve_compact_spec, resolve_config, resolve_target_policy,
};
pub use engine::{BasicCompactionEngine, EngineError};
pub use plugin::CompactionBasicPlugin;
pub use region::select_compactable_range;
pub use summarizer::{
    ABORTED, CHECKPOINT_PREAMBLE, COMPACTION_INSTRUCTION, MAX_TOKENS, SUMMARY_CLOSE_TAG,
    SUMMARY_OPEN_TAG, SummarizationInput, SummarizeError, Summarizer, SummaryCall, SummaryFuture,
    SummaryResult, frame_summary, summarize_with_model,
};
