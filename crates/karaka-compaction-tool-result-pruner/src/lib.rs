//! dsh's model-free tool-result pruner
//! (`@deepseek-ai/dsh-compaction-tool-result-pruner`,
//! `packages/compaction/compaction-tool-result-pruner`): a tool result whose
//! text is longer than a threshold keeps its head and tail, and its middle
//! gives way to a marker, through a surface replacement the log alone
//! replays. compaction-basic runs it before it summarizes, on pressure and
//! on a context overflow.

mod config;
mod plugin;
mod pruner;

pub use config::{DEFAULTS, PRUNE_MARKER, ResolvedConfig, code_point_length, resolve_config};
pub use plugin::ToolResultPrunerPlugin;
pub use pruner::{PruneResult, PrunedEntry, ToolResultPruner};
