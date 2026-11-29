//! The four `compaction/*` events: log-only, never on the surface. (dsh:
//! `compaction/start`, `compaction/summary`, `compaction/end` and
//! `compaction/prune` in `compaction/src/types.ts`.)
//!
//! They are the compaction package's own events, as dsh declares them in
//! `dsh-compaction` rather than in its session package, so `karaka-session`
//! keeps them as passthrough events, as it keeps every plugin's. Here they
//! are typed. Each serializes in the order dsh's writers build it
//! (`compaction-basic/src/region.ts`, `compaction-tool-result-pruner/src/
//! index.ts`), so one written here reads as dsh's, and one dsh wrote
//! round-trips to the same text. Keys this build doesn't know are kept,
//! last.

use karaka_session::{ContentBlock, Extra, Passthrough, Seq, SessionEvent, TokenUsage};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// `compaction/start`.
pub const START: &str = "compaction/start";
/// `compaction/summary`.
pub const SUMMARY: &str = "compaction/summary";
/// `compaction/end`.
pub const END: &str = "compaction/end";
/// `compaction/prune`.
pub const PRUNE: &str = "compaction/prune";

/// One compaction's identity, shared by its whole lifecycle. (dsh:
/// `CompactionId`.)
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CompactionId(pub String);

impl CompactionId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CompactionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A replaced range's first and last surface nodes: a span by surface
/// position, so `start` may be the greater seq. (dsh: `shadowedRange`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowedRange {
    pub start: Seq,
    pub end: Seq,
}

/// `compaction/start`: the compaction lock, held until its
/// `compaction/end`. A turn owns it, or `None` for a manual compaction
/// between turns. (`{ compactionId, sourceCommandId?, turn }`.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionStart {
    pub compaction_id: CompactionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_command_id: Option<String>,
    /// Always written: `null` for no turn.
    #[serde(deserialize_with = "present_or_null")]
    pub turn: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `compaction/summary`: the summary, what it was made from, and the call
/// that made it. The `user/message` right after it replaces the range on
/// the surface; this event is that replacement's shadow price.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSummary {
    pub compaction_id: CompactionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_command_id: Option<String>,
    pub summary: Vec<ContentBlock>,
    /// The provider's complete output, before the safe summary was taken
    /// from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Vec<ContentBlock>>,
    /// The summary was one call through the LLM seam; written only as
    /// `true`, and only with `raw_output`.
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "only_true"
    )]
    pub llm_stream_call: bool,
    pub shadowed_range: ShadowedRange,
    /// Every shadowed surface node, in surface order.
    pub shadowed_seqs: Vec<Seq>,
    /// The shadowed content's heuristic price.
    pub shadowed_token_count: u64,
    /// The route that wrote the summary.
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `compaction/end`: releases the lock; `error` marks an attempt that
/// failed. (`{ compactionId, sourceCommandId?, turn, error? }`.)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionEnd {
    pub compaction_id: CompactionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_command_id: Option<String>,
    #[serde(deserialize_with = "present_or_null")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `compaction/prune`: the shadow price of one model-free replacement,
/// which must be appended right after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionPrune {
    pub shadowed_range: ShadowedRange,
    pub shadowed_seqs: Vec<Seq>,
    pub shadowed_token_count: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// One `compaction/*` event.
///
/// The summary is boxed: it is many times the size of the others.
#[derive(Clone, Debug, PartialEq)]
pub enum CompactionEvent {
    Start(CompactionStart),
    Summary(Box<CompactionSummary>),
    End(CompactionEnd),
    Prune(CompactionPrune),
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// `true`, or absent; `false` isn't written by v4.
fn only_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    match bool::deserialize(deserializer)? {
        true => Ok(true),
        false => Err(D::Error::custom("llmStreamCall must be true when present")),
    }
}

/// A field that must be there, as a number or `null`.
fn present_or_null<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(deserializer)
}

fn read<T: DeserializeOwned>(kind: &str, data: &Value) -> Result<T, String> {
    serde_json::from_value(data.clone()).map_err(|error| format!("{kind}: {error}"))
}

impl CompactionEvent {
    /// The event's type.
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::Start(_) => START,
            Self::Summary(_) => SUMMARY,
            Self::End(_) => END,
            Self::Prune(_) => PRUNE,
        }
    }

    /// `event` as a compaction event: `None` when it isn't one, an error
    /// when its data doesn't fit.
    pub fn from_event(event: &SessionEvent) -> Option<Result<Self, String>> {
        let SessionEvent::Passthrough(passthrough) = event else {
            return None;
        };
        let data = &passthrough.data;
        Some(match passthrough.event_type.as_str() {
            START => read(START, data).map(Self::Start),
            SUMMARY => read::<CompactionSummary>(SUMMARY, data).and_then(|summary| {
                if summary.llm_stream_call && summary.raw_output.is_none() {
                    Err(format!("{SUMMARY}: llmStreamCall requires rawOutput"))
                } else {
                    Ok(Self::Summary(Box::new(summary)))
                }
            }),
            END => read(END, data).map(Self::End),
            PRUNE => read(PRUNE, data).map(Self::Prune),
            _ => return None,
        })
    }

    /// The event's data, in dsh's order.
    pub fn data(&self) -> Value {
        let data = match self {
            Self::Start(data) => serde_json::to_value(data),
            Self::Summary(data) => serde_json::to_value(data),
            Self::End(data) => serde_json::to_value(data),
            Self::Prune(data) => serde_json::to_value(data),
        };
        data.expect("compaction event data serializes to JSON")
    }

    /// The session event to append: log-only, with no surface op.
    pub fn to_event(&self) -> SessionEvent {
        SessionEvent::Passthrough(Passthrough {
            event_type: self.event_type().into(),
            data: self.data(),
            surface_op: None,
            source_event_seqs: None,
        })
    }
}

/// The shadow price a metering event states for the replacement right
/// after it: the replaced range, its nodes, and their heuristic price.
/// (dsh: the shared shadow-price protocol of `compaction/summary` and
/// `compaction/prune`.)
///
/// Read from those three fields alone, as dsh's projections read them, so
/// a summary whose other fields this build can't read still prices its
/// replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowPrice {
    pub range: ShadowedRange,
    pub seqs: Vec<Seq>,
    pub tokens: u64,
}

impl ShadowPrice {
    /// `event`'s shadow price, if it is a `compaction/summary` or a
    /// `compaction/prune` that states one.
    pub fn of(event: &SessionEvent) -> Option<Self> {
        let SessionEvent::Passthrough(passthrough) = event else {
            return None;
        };
        if passthrough.event_type != SUMMARY && passthrough.event_type != PRUNE {
            return None;
        }
        let data = &passthrough.data;
        Some(Self {
            range: serde_json::from_value(data.get("shadowedRange")?.clone()).ok()?,
            seqs: serde_json::from_value(data.get("shadowedSeqs")?.clone()).unwrap_or_default(),
            tokens: data.get("shadowedTokenCount")?.as_u64()?,
        })
    }
}
