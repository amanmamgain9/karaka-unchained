//! The engine port: what decides when to compact, and replaces a range of
//! the surface with one summary. (dsh: `CompactionEngine`,
//! `compaction/src/index.ts`.)

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use karaka_agent::{Agent, Cancellation};
use karaka_session::{ContentBlock, Seq};

use crate::{CompactionId, ShadowedRange};

/// Why automatic policy asks an engine to consider compacting.
/// (`CompactionTrigger`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionTrigger {
    /// Between steps, for the latest request's pressure. (`'pressure'`.)
    Pressure,
    /// After the provider confirmed the context was too large.
    /// (`'context-overflow'`.)
    ContextOverflow,
}

/// What a compaction that succeeded did. (`CompactionResult`.)
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionResult {
    pub compaction_id: CompactionId,
    /// The command a person compacted with, for a manual compaction.
    pub source_command_id: Option<String>,
    pub start_seq: Seq,
    pub summary_seq: Seq,
    pub end_seq: Seq,
    pub summary: Vec<ContentBlock>,
    /// The replaced range's first and last surface nodes, by position.
    pub shadowed_range: ShadowedRange,
    /// Every replaced node, in surface order.
    pub shadowed_seqs: Vec<Seq>,
    pub shadowed_token_count: u64,
}

/// The classes of a manual compaction's expected failures.
/// (`ManualCompactionErrorCode`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualCompactionErrorCode {
    /// Another compaction is open, or the agent isn't idle. Automatic
    /// paths may raise it too, from the shared lock check.
    Busy,
    Cancelled,
    /// The selected history changed before it could be replaced.
    Changed,
    /// Summarizing, or shrinking the history enough, failed.
    Summary,
    /// Writing the result failed.
    Commit,
    /// Making the result durable failed.
    Persistence,
}

impl ManualCompactionErrorCode {
    /// dsh's code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Cancelled => "cancelled",
            Self::Changed => "changed",
            Self::Summary => "summary",
            Self::Commit => "commit",
            Self::Persistence => "persistence",
        }
    }
}

/// An expected compaction failure, fit to tell a person.
/// (`ManualCompactionError`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualCompactionError {
    pub code: ManualCompactionErrorCode,
    /// The engine's diagnostic.
    pub message: String,
}

impl ManualCompactionError {
    pub fn new(code: ManualCompactionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ManualCompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ManualCompactionError {}

/// Why a compaction failed.
#[derive(Debug)]
pub enum CompactionError {
    /// One of the expected classes.
    Manual(ManualCompactionError),
    /// Anything else, such as a range that isn't balanced, or a summarizer
    /// that failed, in the engine's words.
    Failed(String),
}

impl fmt::Display for CompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual(error) => error.fmt(f),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CompactionError {}

impl From<ManualCompactionError> for CompactionError {
    fn from(error: ManualCompactionError) -> Self {
        Self::Manual(error)
    }
}

/// What an engine's calls resolve to.
pub type CompactionFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, CompactionError>> + Send + 'a>>;

/// The engine: trigger policy, retention and summarizing are its own. A
/// compaction that succeeds replaces one range of the surface with one
/// summary, as a `user/message` whose source is
/// [`compact_checkpoint_source`](crate::compact_checkpoint_source), and no
/// two compactions of a session run at once. One is mounted per runtime,
/// as the `dyn CompactionEngine` port. (dsh: `CompactionEngine`,
/// `ctx.compaction`.)
///
/// The engine finds the agent's session in the store by the agent's id.
/// dsh's methods take an `AbortSignal`; here an automatic compaction takes
/// the turn's [`Cancellation`], which an engine forwards to its summarizer.
///
/// dsh's third method, `compactNow`, compacts an idle session on a
/// person's request, through the agent's `runMaintenance`, which runs a
/// task while the agent is idle and holds back waking input until it
/// settles. Karaka's agents have no such operation, so `compactNow` isn't
/// here; it comes with `/compact`.
pub trait CompactionEngine: Send + Sync {
    /// Considers compacting for `trigger`. Pressure prices the latest
    /// routed request; an overflow may force a useful balanced reduction
    /// below the usual threshold. `None` when there is no safe range to
    /// compact. (`compactIfNeeded`.)
    fn compact_if_needed<'a>(
        &'a self,
        agent: &'a Arc<dyn Agent>,
        trigger: CompactionTrigger,
        cancel: &'a Cancellation,
    ) -> CompactionFuture<'a, Option<CompactionResult>>;

    /// Compacts the surface nodes from `start` to `end`, both included and
    /// by surface position, into one summary. Both edges must be balanced
    /// ([`tool_pairing_balanced_before`](crate::tool_pairing_balanced_before)
    /// and [`tool_pairing_balanced_after`](crate::tool_pairing_balanced_after)).
    /// (`compactRegion`.)
    ///
    /// # Errors
    ///
    /// A compaction is open, or the range is missing, reversed or
    /// unbalanced, or summarizing failed.
    fn compact_region<'a>(
        &'a self,
        start: Seq,
        end: Seq,
        agent: &'a Arc<dyn Agent>,
        cancel: Option<&'a Cancellation>,
    ) -> CompactionFuture<'a, CompactionResult>;
}
