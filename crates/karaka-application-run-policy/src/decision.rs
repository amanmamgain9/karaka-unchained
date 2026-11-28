//! The two pure parts of the policy, over the session's events as JSON,
//! read with the plugin's JavaScript semantics. (Play This Life:
//! `index.mjs`, `toolDecision` and `usageRecords`.)

use karaka_identity::ApplicationOwner;
use karaka_session::Entry;
use serde_json::{Map, Value};

use crate::RunPolicyConfig;

/// What the guard decides about one call. (The plugin: `{ kind }`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(&'static str),
}

/// The event types `tool_decision` reads.
pub const DECISION_TYPES: [&str; 5] = [
    "turn/start",
    "user/message",
    "tool/call",
    "turn/end",
    "tool/result",
];

/// The event types `usage_records` reads.
pub const USAGE_TYPES: [&str; 3] = [
    "compaction/start",
    "assistant/message",
    "compaction/summary",
];

/// The events of `entries` whose type is one of `types`, as JSON, in log
/// order: what the two functions read, and nothing else they skip.
pub fn events_json(entries: &[Entry], types: &[&str]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| types.contains(&entry.event.event_type()))
        .filter_map(|entry| serde_json::to_value(entry).ok())
        .collect()
}

fn of_type(event: &Value, kind: &str) -> bool {
    event.get("type").and_then(Value::as_str) == Some(kind)
}

fn data<'a>(event: &'a Value, key: &str) -> Option<&'a Value> {
    event.get("data").and_then(|data| data.get(key))
}

/// Whether the call `call_id` of `tool_name`, with `args`, may run: it
/// must be an application tool's call recorded in the turn that is open,
/// not ended and not answered, and, for a request-bound tool, carry the
/// turn's request id as `batchId`. Other tools are allowed: a preset's
/// restrictions decide who may call them. (The plugin: `toolDecision`.)
pub fn tool_decision(
    events: &[Value],
    call_id: &str,
    tool_name: &str,
    config: &RunPolicyConfig,
    args: &Value,
) -> Decision {
    if !config
        .application_tools
        .iter()
        .any(|name| name == tool_name)
    {
        return Decision::Allow;
    }
    let Some(start) = events
        .iter()
        .rposition(|event| of_type(event, "turn/start"))
    else {
        return Decision::Deny("Tool calls require an active turn.");
    };
    let Some(turn) = data(&events[start], "turn") else {
        return Decision::Deny("Tool calls require an active turn.");
    };
    let request_id = events[start..]
        .iter()
        .rev()
        .find(|event| {
            of_type(event, "user/message")
                && data(event, "source").and_then(|source| source.get("kind"))
                    == Some(&Value::from("user"))
        })
        .and_then(|event| data(event, "source"))
        .and_then(|source| source.get("rpcId"));
    let truthy = |value: Option<&Value>| match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    };
    if config.request_id_tools.iter().any(|name| name == tool_name)
        && (!truthy(request_id) || args.get("batchId") != request_id)
    {
        return Decision::Deny("Use the current request identifier as batchId.");
    }
    let call = |event: &&Value| {
        of_type(event, "tool/call")
            && data(event, "turn") == Some(turn)
            && data(event, "callId").and_then(Value::as_str) == Some(call_id)
    };
    if !events
        .iter()
        .filter(call)
        .any(|event| data(event, "name").and_then(Value::as_str) == Some(tool_name))
    {
        return Decision::Deny("Tool call must be recorded in the active turn.");
    }
    let ended = events
        .iter()
        .any(|event| of_type(event, "turn/end") && data(event, "turn") == Some(turn));
    let recorded = events.iter().filter(call).count();
    let answered = events.iter().any(|event| {
        of_type(event, "tool/result")
            && data(event, "turn") == Some(turn)
            && data(event, "message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array)
                .is_some_and(|content| {
                    content.iter().any(|block| {
                        block.get("type").and_then(Value::as_str) == Some("tool-result")
                            && block.get("toolCallId").and_then(Value::as_str) == Some(call_id)
                    })
                })
    });
    if ended || recorded != 1 || answered {
        return Decision::Deny("This tool invocation has already ended or is ambiguous.");
    }
    Decision::Allow
}

/// The usage records of chat `chat_id` after the event `after`: one per
/// assistant message with usage, and one per compaction summary with
/// usage, with the turn its compaction started in. Identity and
/// accounting only, never content. Nothing without an owner. (The plugin:
/// `usageRecords`.)
///
/// Each record's keys are in the plugin's order: the owner's
/// `applicationId`, `tenantId` and `userId`, then `chatId`,
/// `eventSequence`, `sourceKind`, `turn`, `step` and `usage`.
pub fn usage_records(
    events: &[Value],
    chat_id: &str,
    owner: Option<&ApplicationOwner>,
    after: i64,
) -> Vec<Map<String, Value>> {
    let Some(owner) = owner else {
        return Vec::new();
    };
    let mut compactions: Vec<(Value, Option<Value>)> = Vec::new();
    let mut records = Vec::new();
    for event in events {
        if of_type(event, "compaction/start")
            && let Some(id) = data(event, "compactionId")
        {
            let turn = data(event, "turn").cloned();
            match compactions.iter_mut().find(|(known, _)| known == id) {
                Some(entry) => entry.1 = turn,
                None => compactions.push((id.clone(), turn)),
            }
        }
        let seq = event.get("seq").and_then(Value::as_i64).unwrap_or(-1);
        let usage = match data(event, "usage") {
            None | Some(Value::Null | Value::Bool(false)) => continue,
            Some(usage) => usage.clone(),
        };
        if seq <= after {
            continue;
        }
        let mut record = Map::new();
        record.insert("applicationId".into(), owner.application_id.as_str().into());
        record.insert("tenantId".into(), owner.tenant_id.as_str().into());
        record.insert("userId".into(), owner.user_id.as_str().into());
        record.insert("chatId".into(), chat_id.into());
        record.insert("eventSequence".into(), seq.into());
        if of_type(event, "assistant/message") {
            record.insert("sourceKind".into(), "assistant".into());
            // A key JavaScript would hold as `undefined` isn't written.
            for key in ["turn", "step"] {
                if let Some(value) = data(event, key) {
                    record.insert(key.into(), value.clone());
                }
            }
            record.insert("usage".into(), usage);
            records.push(record);
        } else if of_type(event, "compaction/summary") {
            record.insert("sourceKind".into(), "compaction".into());
            let turn = data(event, "compactionId").and_then(|id| {
                compactions
                    .iter()
                    .find(|(known, _)| known == id)
                    .and_then(|(_, turn)| turn.clone())
            });
            // Only a numeric turn is kept, as the plugin's `typeof`.
            if let Some(turn) = turn.filter(Value::is_number) {
                record.insert("turn".into(), turn);
            }
            record.insert("usage".into(), usage);
            records.push(record);
        }
    }
    records
}
