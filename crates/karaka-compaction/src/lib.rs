//! The compaction seam. (dsh: `@deepseek-ai/dsh-compaction`,
//! `packages/compaction/compaction`.)
//!
//! An engine (`karaka-compaction-basic`) decides when to compact, and
//! replaces a range of a session's surface with one summary: a
//! `compaction/start`, a `compaction/summary`, the replacement
//! `user/message` whose source is a checkpoint, then a `compaction/end`. A
//! model-free replacement, such as a pruned tool result, is a
//! `compaction/prune` and its replacement. The `compaction/*` events are
//! log-only; the metering events before a replacement state its shadow
//! price, which the token meter's projections read.
//!
//! - `events.rs`: the four events, and the shadow price.
//! - `checkpoint.rs`: the checkpoint source and its predicate.
//! - `pairing.rs`: tool-pairing balance.
//! - `engine.rs`: the engine port, its result and its errors.
//! - `hooks.rs`: the `compaction/summary-error` waterfall.
//! - `plugin.rs`: the plugin that provides the hooks.

mod checkpoint;
mod engine;
mod events;
mod hooks;
mod pairing;
mod plugin;

pub use checkpoint::{
    CHECKPOINT_KIND, CheckpointSource, checkpoint_of, compact_checkpoint_source,
    is_compact_checkpoint_source,
};
pub use engine::{
    CompactionEngine, CompactionError, CompactionFuture, CompactionResult, CompactionTrigger,
    ManualCompactionError, ManualCompactionErrorCode,
};
pub use events::{
    CompactionEnd, CompactionEvent, CompactionId, CompactionPrune, CompactionStart,
    CompactionSummary, END, PRUNE, START, SUMMARY, ShadowPrice, ShadowedRange,
};
pub use hooks::{
    SummaryError, SummaryErrorHooks, SummaryErrorListener, SummaryErrorNext,
    SummaryErrorRegistration,
};
pub use pairing::{cut_balances, tool_pairing_balanced_after, tool_pairing_balanced_before};
pub use plugin::CompactionHooksPlugin;
