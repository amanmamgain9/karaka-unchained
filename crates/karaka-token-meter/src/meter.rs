//! [`TokenMeter`]: each session's replay fold, and [`measure`](TokenMeter::measure).
//! (dsh: `token-meter/src/index.ts`.)

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use karaka_model::BlockAssembler;
use karaka_session::{
    AssistantMessage, Entry, RequestHeader, Seq, Session, SessionEvent, SessionId, TokenUsage,
    canonical_header, chunk_event, expand_stream, header_equals,
};
use serde_json::Value;

use crate::estimate::{ROLE_OVERHEAD, estimate_content, estimate_tools_tokens};
use crate::surface::{MeterNode, commit, plan, surface_event};

/// What a measurement's signed surface delta starts from.
/// (`TokenMeasurementBaseline`.)
#[derive(Clone, Debug, PartialEq)]
pub enum Baseline {
    /// Nothing to measure yet.
    None,
    /// The heuristic price of the whole request.
    Estimated(u64),
    /// A provider's reported usage, for a matching request.
    Usage { tokens: u64, usage: TokenUsage },
}

impl Baseline {
    pub fn tokens(&self) -> u64 {
        match self {
            Self::None => 0,
            Self::Estimated(tokens) | Self::Usage { tokens, .. } => *tokens,
        }
    }
}

/// One node of the measured surface. (`TokenSurfaceNode`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenSurfaceNode {
    pub seq: Seq,
    /// The node's request price on the measured route.
    pub tokens: u64,
    /// The same message's heuristic price, whatever the route.
    pub heuristic_tokens: u64,
}

/// A session's request pressure and surface, at one point of its log.
/// (`TokenMeasurement`.)
#[derive(Clone, Debug, PartialEq)]
pub struct TokenMeasurement {
    /// How many events were folded: the next unread seq.
    pub log_revision: u64,
    pub baseline: Baseline,
    /// The surface's signed repricing relative to the baseline's anchor.
    pub surface_delta_tokens: i64,
    /// The request's and its answer's pressure, never below 0.
    pub total_tokens: u64,
    /// The surface's request price: the nodes' `tokens`, summed.
    pub surface_tokens: u64,
    /// The surface, head first.
    pub nodes: Vec<TokenSurfaceNode>,
}

/// The facts of the latest successful call. (`MeasurementAnchor`.)
#[derive(Clone, Debug)]
struct Anchor {
    header: Option<RequestHeader>,
    /// The surface just before the call's answer joined it.
    nodes: Vec<MeterNode>,
    /// The heuristic price of what the provider sent.
    assistant_tokens: u64,
    usage: Option<TokenUsage>,
}

#[derive(Clone, Debug, Default)]
struct ReplayState {
    consumed: u64,
    header: Option<RequestHeader>,
    surface: Vec<MeterNode>,
    step_start: Option<(u64, u64)>,
    anchor: Option<Anchor>,
}

/// Measures sessions by replaying their logs. One state each, kept by id
/// and caught up at each measurement. (dsh: `TokenMeter`, `ctx.tokenMeter`.)
///
/// dsh also folds eagerly as each event lands, for read latency; here a
/// measurement catches up itself.
#[derive(Debug, Default)]
pub struct TokenMeter {
    states: Mutex<HashMap<SessionId, ReplayState>>,
}

/// The four disjoint usage buckets, summed; reasoning is already output.
/// (`usageTokens`.)
pub fn usage_tokens(usage: &TokenUsage) -> u64 {
    usage.input_tokens
        + usage.cache_read_tokens.unwrap_or(0)
        + usage.cache_write_tokens.unwrap_or(0)
        + usage.output_tokens
}

fn optional_header_equals(left: Option<&RequestHeader>, right: Option<&RequestHeader>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => header_equals(left, right),
        (None, None) => true,
        _ => false,
    }
}

impl TokenMeter {
    pub fn new() -> Self {
        Self::default()
    }

    fn states(&self) -> MutexGuard<'_, HashMap<SessionId, ReplayState>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `session`'s request pressure and surface, through its last event.
    /// `request_header`, when given, is the envelope priced in place of
    /// the latest logged one. (dsh: `measure`.)
    ///
    /// Provider usage is the baseline only when the latest successful
    /// call's envelope matches and its total is no lower than that call's
    /// whole heuristic price; otherwise the whole request is estimated.
    ///
    /// # Errors
    ///
    /// A log the fold can't read, in dsh's words: a step that doesn't
    /// close, a replacement off the surface, an unreadable stream. The
    /// event stays unread, so it fails the same way again.
    pub fn measure(
        &self,
        session: &Session,
        request_header: Option<&RequestHeader>,
    ) -> Result<TokenMeasurement, String> {
        let mut states = self.states();
        let state = states.entry(session.id().clone()).or_default();
        // A session the store started again from less is replayed afresh.
        if state.consumed > session.len() as u64 {
            *state = ReplayState::default();
        }
        for entry in session.events_since(Seq(state.consumed)) {
            fold_event(state, &entry)?;
            state.consumed += 1;
        }
        let header = match request_header {
            Some(header) => Some(canonical_header(header)),
            None => state.header.clone(),
        };
        let surface_tokens: u64 = state.surface.iter().map(|node| node.heuristic_tokens).sum();
        let (baseline, surface_delta_tokens) = match &state.anchor {
            Some(anchor) if optional_header_equals(anchor.header.as_ref(), header.as_ref()) => {
                let anchor_surface: u64 = anchor
                    .nodes
                    .iter()
                    .map(|node| node.heuristic_tokens)
                    .sum::<u64>()
                    + anchor.assistant_tokens;
                let estimated = estimate_tools_tokens(header.as_ref()) + anchor_surface;
                let baseline = match &anchor.usage {
                    Some(usage) if usage_tokens(usage) >= estimated => Baseline::Usage {
                        tokens: usage_tokens(usage),
                        usage: usage.clone(),
                    },
                    _ => Baseline::Estimated(estimated),
                };
                (baseline, surface_tokens as i64 - anchor_surface as i64)
            }
            _ if header.is_none() && surface_tokens == 0 => (Baseline::None, 0),
            _ => (
                Baseline::Estimated(estimate_tools_tokens(header.as_ref()) + surface_tokens),
                0,
            ),
        };
        Ok(TokenMeasurement {
            log_revision: state.consumed,
            total_tokens: (baseline.tokens() as i64 + surface_delta_tokens).max(0) as u64,
            baseline,
            surface_delta_tokens,
            surface_tokens,
            nodes: state
                .surface
                .iter()
                .map(|node| TokenSurfaceNode {
                    seq: Seq(node.seq),
                    tokens: node.heuristic_tokens,
                    heuristic_tokens: node.heuristic_tokens,
                })
                .collect(),
        })
    }

    /// One message's heuristic price. (dsh: `estimateMessage`.)
    pub fn estimate_message(&self, role: &str, content: &[Value]) -> u64 {
        crate::estimate::estimate_message(role, content)
    }
}

/// Folds one event, every fallible step first, so a bad event changes
/// nothing. (`_foldEvent`.)
fn fold_event(state: &mut ReplayState, entry: &Entry) -> Result<(), String> {
    let seq = entry.seq.0;
    let mut next_header = state.header.clone();
    let mut next_step = state.step_start;
    match &entry.event {
        SessionEvent::RequestHeader(data) => next_header = Some(canonical_header(&data.header)),
        SessionEvent::StepStart(step) => {
            if let Some((turn, open)) = state.step_start {
                return Err(format!(
                    "token meter: step/start at seq {seq} arrived before turn {turn}/step {open} ended"
                ));
            }
            next_step = Some((step.turn, step.step));
        }
        SessionEvent::StepEnd(step) => {
            if state.step_start != Some((step.turn, step.step)) {
                return Err(format!(
                    "token meter: step/end at seq {seq} has no matching step/start event"
                ));
            }
            next_step = None;
        }
        _ => {}
    }
    let surface = surface_event(entry);
    let planned = match &surface {
        Some(event) => Some(plan(&state.surface, event)?),
        None => None,
    };
    let mut next_anchor = None;
    if let SessionEvent::AssistantMessage { data, .. } = &entry.event {
        if state.step_start != Some((data.turn, data.step)) {
            return Err(format!(
                "token meter: assistant/message at seq {seq} has no matching step/start event"
            ));
        }
        let event_tokens = planned.map_or(0, |plan| plan.tokens);
        // Only the surface before the answer is priced by this call; the
        // provider's output is priced from its stream, apart from any
        // rewrite of the durable message.
        next_anchor = Some(match (&data.usage, &next_header) {
            (Some(usage), Some(_)) => Anchor {
                header: next_header.clone(),
                nodes: state.surface.clone(),
                assistant_tokens: provider_tokens(seq, &data.stream, &data.message)?,
                usage: Some(usage.clone()),
            },
            _ => Anchor {
                header: next_header.clone(),
                nodes: state.surface.clone(),
                assistant_tokens: event_tokens,
                usage: None,
            },
        });
    }
    state.header = next_header;
    state.step_start = next_step;
    if let Some(plan) = planned {
        commit(&mut state.surface, &plan);
    }
    if next_anchor.is_some() {
        state.anchor = next_anchor;
    }
    Ok(())
}

/// The heuristic price of a call's output, assembled from its exact
/// stream; 0 when it assembles to nothing. (`_estimateProviderAssistant`.)
fn provider_tokens(seq: u64, stream: &[Value], message: &AssistantMessage) -> Result<u64, String> {
    let timed = expand_stream(stream).map_err(|_| {
        format!("token meter: assistant/message at seq {seq} has an invalid embedded stream")
    })?;
    let mut assembler = BlockAssembler::new();
    for chunk in &timed {
        if let Some(event) = chunk_event(&chunk.chunk) {
            assembler.push(&event);
        }
    }
    let blocks = assembler.blocks();
    if blocks.is_empty() {
        return Ok(0);
    }
    let source = &message.source;
    let assembled = AssistantMessage::from_model("", &source.provider, &source.model, &blocks);
    let content: Vec<Value> = assembled
        .content
        .iter()
        .filter_map(|block| serde_json::to_value(block).ok())
        .collect();
    Ok(estimate_content(&content) + ROLE_OVERHEAD)
}
