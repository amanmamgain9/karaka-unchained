//! A surface event's message and placement, and the positional fold that
//! prices the surface. (dsh: `deriveEventMessage` and `isSurfaceEvent` in
//! `core/session/src/surface.ts`, and `token-meter/src/surface-fold.ts`.)

use karaka_session::Entry;
use serde_json::Value;

use crate::estimate::estimate_message;

/// The types that join the surface, when they carry a `surfaceOp`.
/// (dsh: `SURFACE_EVENT_TYPES`.)
const SURFACE_TYPES: [&str; 5] = [
    "system/message",
    "developer/message",
    "user/message",
    "assistant/message",
    "tool/result",
];

/// Where a surface event goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Append,
    /// Takes the place of the nodes from `start` to `end`, by surface
    /// position.
    Replace {
        start: u64,
        end: u64,
    },
}

/// A surface event, read from its v4 JSON.
#[derive(Clone, Debug)]
pub struct SurfaceEvent {
    pub seq: u64,
    pub event_type: String,
    pub placement: Placement,
    /// The model-visible message it derives, as its role and content; `None`
    /// when it derives none.
    pub message: Option<(String, Vec<Value>)>,
}

impl SurfaceEvent {
    /// The message's heuristic price; 0 when it derives none.
    pub fn tokens(&self) -> u64 {
        self.message
            .as_ref()
            .map_or(0, |(role, content)| estimate_message(role, content))
    }
}

/// `entry` as a surface event, or `None` when it isn't one.
/// (`isSurfaceEvent` and `deriveEventMessage`.)
pub fn surface_event(entry: &Entry) -> Option<SurfaceEvent> {
    let event_type = entry.event.event_type();
    if !SURFACE_TYPES.contains(&event_type) {
        return None;
    }
    let row = serde_json::to_value(entry).ok()?;
    let placement = match row.get("surfaceOp")? {
        Value::String(op) if op == "append" => Placement::Append,
        Value::Object(op) => Placement::Replace {
            start: op.get("startSeq")?.as_u64()?,
            end: op.get("endSeq")?.as_u64()?,
        },
        _ => return None,
    };
    let data = row.get("data")?;
    let message = match event_type {
        // Ordinary prompts and injected context keep their own framing.
        "user/message" => Some(data),
        // Empty system, developer and assistant nodes keep their places
        // without adding a message.
        "system/message" | "developer/message" | "assistant/message" => data
            .get("message")
            .filter(|message| !content_of(message).is_empty()),
        _ => data.get("message"),
    };
    let message = message.map(|message| {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        (role, content_of(message).to_vec())
    });
    Some(SurfaceEvent {
        seq: entry.seq.0,
        event_type: event_type.to_owned(),
        placement,
        message,
    })
}

fn content_of(message: &Value) -> &[Value] {
    message
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// One priced node of the surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeterNode {
    pub seq: u64,
    /// The heuristic price of the node's exact message.
    pub heuristic_tokens: u64,
}

/// One surface event's placement, checked, before the surface changes.
/// (`SurfaceTokenPlan`.)
#[derive(Clone, Copy, Debug)]
pub struct SurfacePlan {
    /// The event's own message's price.
    pub tokens: u64,
    pub node: MeterNode,
    /// `None` to append; the inclusive range of node indexes replaced.
    pub target: Option<(usize, usize)>,
}

/// Plans `event` over `nodes` without changing them. (`planSurfaceTokens`.)
///
/// # Errors
///
/// A replacement naming a range that isn't on the surface: the log was
/// checked as it was appended, so this is corruption.
pub fn plan(nodes: &[MeterNode], event: &SurfaceEvent) -> Result<SurfacePlan, String> {
    let tokens = event.tokens();
    let node = MeterNode {
        seq: event.seq,
        heuristic_tokens: tokens,
    };
    let Placement::Replace { start, end } = event.placement else {
        return Ok(SurfacePlan {
            tokens,
            node,
            target: None,
        });
    };
    let find = |seq: u64| nodes.iter().position(|node| node.seq == seq);
    match (find(start), find(end)) {
        (Some(first), Some(last)) if first <= last => Ok(SurfacePlan {
            tokens,
            node,
            target: Some((first, last)),
        }),
        _ => Err(format!(
            "token surface: replace at seq {} has invalid current range {start}-{end}",
            event.seq
        )),
    }
}

/// Applies a plan made against `nodes`. (`commitSurfaceTokens`.)
pub fn commit(nodes: &mut Vec<MeterNode>, plan: &SurfacePlan) {
    match plan.target {
        None => nodes.push(plan.node),
        Some((first, last)) => {
            nodes.splice(first..=last, [plan.node]);
        }
    }
}
