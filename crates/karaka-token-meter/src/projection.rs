//! The meter's three projection units: `tokenUsage`, `contextPressure` and
//! `contextBreakdown`. (dsh: `token-meter/src/usage-projection.ts`,
//! `surface-projection.ts` and `breakdown-projection.ts`.)
//!
//! Their states have dsh's JSON shapes and versions, so a checkpoint reads
//! as dsh's would.
//!
//! # Shadow prices
//!
//! The pressure and breakdown units keep running totals, not per-node
//! prices. A replacement is priced by the metering event right before it,
//! `compaction/summary` or `compaction/prune`, which states the price of
//! the exact range it replaces. A replacement with no such claim folds at
//! zero. One whose claim names another range is a producer's broken
//! contract, which dsh throws on; a Karaka unit can't fail, and a panic
//! there would land inside the append, so it folds at zero too.

use karaka_session::{Entry, SessionEvent, SessionHeader, TokenUsage, expand_stream};
use karaka_session_projection::{ClientView, Projection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::estimate::estimate_tools_tokens;
use crate::surface::{Placement, surface_event};

/// The four disjoint buckets of provider usage. (`TokenUsageProjection`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBuckets {
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl UsageBuckets {
    fn from(usage: &TokenUsage) -> Self {
        Self {
            uncached_input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens.unwrap_or(0),
            cache_write_tokens: usage.cache_write_tokens.unwrap_or(0),
        }
    }
}

/// The usage one assistant settlement reports for its attempt: the
/// message's, or the last `usage` chunk of its stream. (`usageOf`.)
fn usage_of(entry: &Entry) -> Option<TokenUsage> {
    let stream = match &entry.event {
        SessionEvent::AssistantMessage { data, .. } => {
            if let Some(usage) = &data.usage {
                return Some(usage.clone());
            }
            &data.stream
        }
        SessionEvent::AssistantAttempt(data) => &data.stream,
        _ => return None,
    };
    let chunks = expand_stream(stream).ok()?;
    chunks
        .iter()
        .rev()
        .find(|chunk| chunk.chunk.get("type").and_then(Value::as_str) == Some("usage"))
        .and_then(|chunk| serde_json::from_value(chunk.chunk.get("usage")?.clone()).ok())
}

/// An assistant settlement's turn and step.
fn turn_step(entry: &Entry) -> Option<(u64, u64)> {
    match &entry.event {
        SessionEvent::AssistantMessage { data, .. } => Some((data.turn, data.step)),
        SessionEvent::AssistantAttempt(data) => Some((data.turn, data.step)),
        _ => None,
    }
}

/// A passthrough event of `kind`, as its data.
fn passthrough<'a>(entry: &'a Entry, kind: &str) -> Option<&'a Value> {
    match &entry.event {
        SessionEvent::Passthrough(event) if event.event_type == kind => Some(&event.data),
        _ => None,
    }
}

/// The last sample, which a final sample of the same attempt replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSample {
    pub turn: u64,
    pub step: u64,
    pub buckets: UsageBuckets,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsageState {
    pub totals: UsageBuckets,
    pub last: Option<LastSample>,
}

/// `tokenUsage`: provider usage over the whole log. A final sample of an
/// attempt replaces its streaming one; `llm/retry-started` ends that, so a
/// retried attempt adds its own. (`tokenUsageProjectionDefinition`.)
#[derive(Debug, Default)]
pub struct TokenUsageProjection;

impl Projection for TokenUsageProjection {
    const KEY: &'static str = "tokenUsage";
    type State = TokenUsageState;

    fn state_version(&self) -> u64 {
        2
    }

    fn init(&self, _: &SessionHeader, _: u64) -> TokenUsageState {
        TokenUsageState::default()
    }

    fn apply(&self, state: &TokenUsageState, entry: &Entry) -> Option<TokenUsageState> {
        if let Some(retry) = passthrough(entry, "llm/retry-started") {
            let attempt = (
                retry.get("turn").and_then(Value::as_u64),
                retry.get("step").and_then(Value::as_u64),
            );
            return match state.last {
                Some(last) if attempt == (Some(last.turn), Some(last.step)) => {
                    Some(TokenUsageState {
                        totals: state.totals,
                        last: None,
                    })
                }
                _ => None,
            };
        }
        let (turn, step) = turn_step(entry)?;
        let buckets = UsageBuckets::from(&usage_of(entry)?);
        let previous = state
            .last
            .filter(|last| last.turn == turn && last.step == step)
            .map(|last| last.buckets);
        if previous == Some(buckets) {
            return None;
        }
        let previous = previous.unwrap_or_default();
        let totals = state.totals;
        Some(TokenUsageState {
            totals: UsageBuckets {
                uncached_input_tokens: totals.uncached_input_tokens
                    - previous.uncached_input_tokens
                    + buckets.uncached_input_tokens,
                output_tokens: totals.output_tokens - previous.output_tokens
                    + buckets.output_tokens,
                cache_read_tokens: totals.cache_read_tokens - previous.cache_read_tokens
                    + buckets.cache_read_tokens,
                cache_write_tokens: totals.cache_write_tokens - previous.cache_write_tokens
                    + buckets.cache_write_tokens,
            },
            last: Some(LastSample {
                turn,
                step,
                buckets,
            }),
        })
    }
}

impl ClientView for TokenUsageProjection {
    type View = UsageBuckets;

    fn view(&self, state: &TokenUsageState) -> UsageBuckets {
        state.totals
    }
}

/// One armed shadow price: what the next event's replaced range cost.
/// (`ShadowPriceClaim`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowClaim {
    pub start: u64,
    pub end: u64,
    pub tokens: u64,
}

/// A metering event's claim, if `entry` is one.
fn shadow_price(entry: &Entry) -> Option<(ShadowClaim, Vec<u64>)> {
    let data = passthrough(entry, "compaction/summary")
        .or_else(|| passthrough(entry, "compaction/prune"))?;
    let range = data.get("shadowedRange")?;
    let claim = ShadowClaim {
        start: range.get("start")?.as_u64()?,
        end: range.get("end")?.as_u64()?,
        tokens: data.get("shadowedTokenCount")?.as_u64()?,
    };
    let seqs = data
        .get("shadowedSeqs")
        .and_then(Value::as_array)
        .map(|seqs| seqs.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    Some((claim, seqs))
}

/// One event on a running surface total: its signed change, and the claim
/// it leaves armed. (`foldSurfaceProjection`.)
fn fold_surface(claim: Option<ShadowClaim>, entry: &Entry) -> (i64, Option<ShadowClaim>) {
    if let Some((claim, _)) = shadow_price(entry) {
        return (0, Some(claim));
    }
    let Some(event) = surface_event(entry) else {
        return (0, None);
    };
    let tokens = event.tokens() as i64;
    match (event.placement, claim) {
        (Placement::Append, _) => (tokens, None),
        (Placement::Replace { start, end }, Some(claim))
            if claim.start == start && claim.end == end =>
        {
            (tokens - claim.tokens as i64, None)
        }
        // No claim, or one for another range: zero.
        (Placement::Replace { .. }, _) => (0, None),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPressureState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_tokens: Option<u64>,
    pub surface_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_surface_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<ShadowClaim>,
}

/// The newest request's prompt size, what the next one's would be, and the
/// newest known context window. (`ContextPressureProjection`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPressure {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projected_tokens: Option<u64>,
}

/// `contextPressure`: the newest usage sample's prompt side, the surface's
/// signed movement since, and the newest `request/context` window, each
/// last-wins. A sample is stamped before its own event joins the surface.
/// (`contextPressureProjectionDefinition`.)
#[derive(Debug, Default)]
pub struct ContextPressureProjection;

impl Projection for ContextPressureProjection {
    const KEY: &'static str = "contextPressure";
    type State = ContextPressureState;

    fn state_version(&self) -> u64 {
        5
    }

    fn init(&self, _: &SessionHeader, _: u64) -> ContextPressureState {
        ContextPressureState::default()
    }

    fn apply(&self, state: &ContextPressureState, entry: &Entry) -> Option<ContextPressureState> {
        let (delta, claim) = fold_surface(state.claim, entry);
        let mut next = *state;
        if let SessionEvent::RequestContext(context) = &entry.event {
            next.context_window = context.context_window;
        }
        if let Some(usage) = usage_of(entry) {
            next.pressure_tokens = Some(
                usage.input_tokens
                    + usage.cache_read_tokens.unwrap_or(0)
                    + usage.cache_write_tokens.unwrap_or(0),
            );
            next.sampled_surface_tokens = Some(next.surface_tokens);
        }
        next.surface_tokens += delta;
        next.claim = claim;
        (next != *state).then_some(next)
    }
}

impl ClientView for ContextPressureProjection {
    type View = ContextPressure;

    fn view(&self, state: &ContextPressureState) -> ContextPressure {
        ContextPressure {
            context_window: state.context_window,
            pressure_tokens: state.pressure_tokens,
            projected_tokens: match (state.pressure_tokens, state.sampled_surface_tokens) {
                (Some(pressure), Some(sampled)) => {
                    Some((pressure as i64 + state.surface_tokens - sampled).max(0) as u64)
                }
                _ => None,
            },
        }
    }
}

/// The heuristic composition of the next request's context.
/// (`ContextBreakdownProjection`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdown {
    /// The last nonempty surviving system prompt's tokens.
    pub system_tokens: u64,
    /// The newest request header's tool schemas.
    pub tools_tokens: u64,
    /// Every other visible node, superseded system prompts included.
    pub message_tokens: u64,
}

/// A surviving `system/message` node and its price.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemNode {
    pub seq: u64,
    pub tokens: u64,
}

/// A breakdown claim: a shadow price and the system prompts inside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BreakdownClaim {
    pub start: u64,
    pub end: u64,
    pub tokens: u64,
    pub system_seqs: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdownState {
    pub systems: Vec<SystemNode>,
    pub surface_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<BreakdownClaim>,
    pub breakdown: ContextBreakdown,
}

/// `contextBreakdown`: system, tools and messages, under the heuristic,
/// with no route pricing. (`contextBreakdownProjectionDefinition`.)
#[derive(Debug, Default)]
pub struct ContextBreakdownProjection;

impl Projection for ContextBreakdownProjection {
    const KEY: &'static str = "contextBreakdown";
    type State = ContextBreakdownState;

    fn state_version(&self) -> u64 {
        6
    }

    fn init(&self, _: &SessionHeader, _: u64) -> ContextBreakdownState {
        ContextBreakdownState::default()
    }

    fn apply(&self, state: &ContextBreakdownState, entry: &Entry) -> Option<ContextBreakdownState> {
        let next = breakdown_apply(state, entry);
        (next != *state).then_some(next)
    }
}

fn breakdown_apply(state: &ContextBreakdownState, entry: &Entry) -> ContextBreakdownState {
    if let Some((claim, shadowed)) = shadow_price(entry) {
        return ContextBreakdownState {
            claim: Some(BreakdownClaim {
                start: claim.start,
                end: claim.end,
                tokens: claim.tokens,
                system_seqs: state
                    .systems
                    .iter()
                    .filter(|system| shadowed.contains(&system.seq))
                    .map(|system| system.seq)
                    .collect(),
            }),
            ..state.clone()
        };
    }
    // A claim prices only the event right after its metering event.
    let claim = state.claim.clone();
    let mut unclaimed = state.clone();
    unclaimed.claim = None;
    if let SessionEvent::RequestHeader(data) = &entry.event {
        unclaimed.breakdown.tools_tokens =
            estimate_tools_tokens(Some(&karaka_session::canonical_header(&data.header)));
        return unclaimed;
    }
    let Some(event) = surface_event(entry) else {
        return unclaimed;
    };
    let tokens = event.tokens();
    let node = SystemNode {
        seq: event.seq,
        tokens,
    };
    let is_system = event.event_type == "system/message";
    let (systems, surface_tokens): (Vec<SystemNode>, i64) = match event.placement {
        Placement::Append => {
            let mut systems = unclaimed.systems.clone();
            if is_system {
                systems.push(node);
            }
            (systems, unclaimed.surface_tokens as i64 + tokens as i64)
        }
        Placement::Replace { start, end } => match &claim {
            // A metered replacement: its claim's price, and the system
            // prompts inside it, leave. A claim for another range, or a
            // system message put in a metered range's place, is a broken
            // contract dsh throws on; it folds at zero here.
            Some(claim) if claim.start == start && claim.end == end && !is_system => (
                unclaimed
                    .systems
                    .iter()
                    .filter(|system| !claim.system_seqs.contains(&system.seq))
                    .copied()
                    .collect(),
                unclaimed.surface_tokens as i64 + tokens as i64 - claim.tokens as i64,
            ),
            Some(_) => (unclaimed.systems.clone(), unclaimed.surface_tokens as i64),
            None => {
                let index = (start == end)
                    .then(|| {
                        unclaimed
                            .systems
                            .iter()
                            .position(|system| system.seq == start)
                    })
                    .flatten();
                match index {
                    // An unmetered range that isn't one system prompt can't
                    // be priced from bounded state: zero.
                    None => (unclaimed.systems.clone(), unclaimed.surface_tokens as i64),
                    Some(index) => {
                        let replaced = unclaimed.systems[index];
                        let mut systems = unclaimed.systems.clone();
                        if is_system {
                            systems[index] = node;
                        } else {
                            systems.remove(index);
                        }
                        (
                            systems,
                            unclaimed.surface_tokens as i64 + tokens as i64
                                - replaced.tokens as i64,
                        )
                    }
                }
            }
        },
    };
    let surface_tokens = surface_tokens.max(0) as u64;
    let system_tokens = systems
        .iter()
        .rev()
        .find(|system| system.tokens > 0)
        .map_or(0, |system| system.tokens);
    unclaimed.breakdown.system_tokens = system_tokens;
    unclaimed.breakdown.message_tokens = surface_tokens.saturating_sub(system_tokens);
    unclaimed.systems = systems;
    unclaimed.surface_tokens = surface_tokens;
    unclaimed
}

impl ClientView for ContextBreakdownProjection {
    type View = ContextBreakdown;

    fn view(&self, state: &ContextBreakdownState) -> ContextBreakdown {
        state.breakdown
    }
}
