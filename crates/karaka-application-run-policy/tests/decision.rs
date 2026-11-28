//! `toolDecision` and `usageRecords`, over logs written as JSON. Play This
//! Life has no spec for the plugin; these cases follow its code branch by
//! branch.

use karaka_application_run_policy::{Decision, RunPolicyConfig, tool_decision, usage_records};
use karaka_identity::{ApplicationId, ApplicationOwner, TenantId, UserId};
use serde_json::{Value, json};

fn config() -> RunPolicyConfig {
    RunPolicyConfig {
        application_id: "app".into(),
        usage_url: "http://127.0.0.1:1/usage".into(),
        max_steps: 10,
        max_duration_ms: 1000,
        application_tools: vec!["read".into(), "write".into()],
        request_id_tools: vec!["write".into()],
    }
}

fn turn_start(seq: u64, turn: u64) -> Value {
    json!({ "type": "turn/start", "seq": seq, "time": 1, "data": { "turn": turn } })
}

fn user(seq: u64, rpc: Option<&str>) -> Value {
    let mut source = json!({ "kind": "user" });
    if let Some(rpc) = rpc {
        source["rpcId"] = json!(rpc);
    }
    json!({ "type": "user/message", "seq": seq, "time": 1, "surfaceOp": "append",
            "data": { "id": "u", "role": "user", "content": [{ "type": "text", "text": "hi" }], "source": source } })
}

fn call(seq: u64, turn: u64, id: &str, name: &str) -> Value {
    json!({ "type": "tool/call", "seq": seq, "time": 1,
            "data": { "turn": turn, "step": 1, "callId": id, "name": name, "arguments": "{}" } })
}

fn result(seq: u64, turn: u64, id: &str) -> Value {
    json!({ "type": "tool/result", "seq": seq, "time": 1, "surfaceOp": "append", "data": {
        "turn": turn, "step": 1,
        "message": { "id": "r", "role": "tool", "content": [{ "type": "tool-result", "toolCallId": id, "toolName": "read", "content": [] }] }
    } })
}

fn decide(events: &[Value], id: &str, name: &str, args: Value) -> Decision {
    tool_decision(events, id, name, &config(), &args)
}

const ACTIVE: &str = "Tool calls require an active turn.";
const BATCH: &str = "Use the current request identifier as batchId.";
const RECORDED: &str = "Tool call must be recorded in the active turn.";
const ENDED: &str = "This tool invocation has already ended or is ambiguous.";

#[test]
fn other_tools_are_left_to_the_presets() {
    assert_eq!(decide(&[], "c", "skill_free", json!({})), Decision::Allow);
}

#[test]
fn an_application_call_needs_an_open_turn_that_recorded_it() {
    assert_eq!(decide(&[], "c", "read", json!({})), Decision::Deny(ACTIVE));
    let log = [turn_start(0, 1), user(1, None), call(2, 1, "c", "read")];
    assert_eq!(decide(&log, "c", "read", json!({})), Decision::Allow);
    // Another call id, or the same id under another name.
    assert_eq!(
        decide(&log, "d", "read", json!({})),
        Decision::Deny(RECORDED)
    );
    assert_eq!(
        decide(&log, "c", "write", json!({ "batchId": null })),
        Decision::Deny(BATCH)
    );
    // A call recorded in an earlier turn isn't this turn's.
    let later = [
        log[0].clone(),
        log[1].clone(),
        log[2].clone(),
        turn_start(3, 2),
    ];
    assert_eq!(
        decide(&later, "c", "read", json!({})),
        Decision::Deny(RECORDED)
    );
}

#[test]
fn an_ended_replayed_or_ambiguous_call_is_refused() {
    let base = vec![turn_start(0, 1), user(1, None), call(2, 1, "c", "read")];
    // Its turn ended.
    let mut ended = base.clone();
    ended.push(json!({ "type": "turn/end", "seq": 3, "time": 1, "data": { "turn": 1, "reason": { "kind": "completed" } } }));
    assert_eq!(
        decide(&ended, "c", "read", json!({})),
        Decision::Deny(ENDED)
    );
    // Its result is in: a replay.
    let mut answered = base.clone();
    answered.push(result(3, 1, "c"));
    assert_eq!(
        decide(&answered, "c", "read", json!({})),
        Decision::Deny(ENDED)
    );
    // Recorded twice: ambiguous.
    let mut twice = base.clone();
    twice.push(call(3, 1, "c", "read"));
    assert_eq!(
        decide(&twice, "c", "read", json!({})),
        Decision::Deny(ENDED)
    );
    // A dsh v4 result names its call on the message, `toolCallId`, not in a
    // `tool-result` content block, so the plugin's check, ported as it
    // reads, doesn't see it: only the turn's end and the dispatched-once
    // set do.
    let mut v4 = base.clone();
    v4.push(json!({ "type": "tool/result", "seq": 3, "time": 1, "surfaceOp": "append", "data": {
        "turn": 1, "step": 1,
        "message": { "id": "r", "role": "tool", "source": { "kind": "tool", "callId": "c" }, "toolCallId": "c",
                     "content": [{ "type": "text", "text": "done" }] }
    } }));
    assert_eq!(decide(&v4, "c", "read", json!({})), Decision::Allow);
    // Another call's result doesn't end this one.
    let mut other = base;
    other.push(result(3, 1, "d"));
    assert_eq!(decide(&other, "c", "read", json!({})), Decision::Allow);
}

#[test]
fn a_request_bound_tool_carries_the_turns_request_id() {
    let log = |rpc: Option<&str>| vec![turn_start(0, 1), user(1, rpc), call(2, 1, "c", "write")];
    assert_eq!(
        decide(&log(None), "c", "write", json!({ "batchId": "r1" })),
        Decision::Deny(BATCH)
    );
    assert_eq!(
        decide(&log(Some("r1")), "c", "write", json!({})),
        Decision::Deny(BATCH)
    );
    assert_eq!(
        decide(&log(Some("r1")), "c", "write", json!({ "batchId": "r2" })),
        Decision::Deny(BATCH)
    );
    assert_eq!(
        decide(&log(Some("r1")), "c", "write", json!({ "batchId": "r1" })),
        Decision::Allow
    );
    // Arguments that aren't an object carry no batchId.
    assert_eq!(
        decide(&log(Some("r1")), "c", "write", json!("r1")),
        Decision::Deny(BATCH)
    );
    // The latest prompt of the open turn counts, not an earlier turn's.
    let mut events = log(Some("old"));
    events.push(turn_start(3, 2));
    events.push(user(4, Some("new")));
    events.push(call(5, 2, "c", "write"));
    assert_eq!(
        decide(&events, "c", "write", json!({ "batchId": "old" })),
        Decision::Deny(BATCH)
    );
    assert_eq!(
        decide(&events, "c", "write", json!({ "batchId": "new" })),
        Decision::Allow
    );
}

fn owner() -> ApplicationOwner {
    ApplicationOwner {
        application_id: ApplicationId::new("app"),
        tenant_id: TenantId::new("t1"),
        user_id: UserId::new("u1"),
    }
}

fn assistant(seq: u64, turn: u64, step: u64, usage: Option<Value>) -> Value {
    let mut data = json!({ "turn": turn, "step": step, "message": { "content": [{ "type": "text", "text": "secret" }] }, "stream": [] });
    if let Some(usage) = usage {
        data["usage"] = usage;
    }
    json!({ "type": "assistant/message", "seq": seq, "time": 1, "surfaceOp": "append", "data": data })
}

#[test]
fn usage_records_carry_accounting_and_identity_only() {
    let usage = json!({ "inputTokens": 10, "outputTokens": 5 });
    let events = [
        assistant(3, 1, 1, Some(usage.clone())),
        assistant(5, 1, 2, None),
        json!({ "type": "compaction/start", "seq": 6, "time": 1, "data": { "compactionId": "k", "turn": 2 } }),
        json!({ "type": "compaction/summary", "seq": 7, "time": 1, "data": { "compactionId": "k", "usage": usage } }),
        json!({ "type": "compaction/summary", "seq": 8, "time": 1, "data": { "compactionId": "unknown", "usage": usage } }),
    ];
    let records: Vec<String> = usage_records(&events, "chat", Some(&owner()), -1)
        .into_iter()
        .map(|record| Value::Object(record).to_string())
        .collect();
    assert_eq!(
        records,
        [
            r#"{"applicationId":"app","tenantId":"t1","userId":"u1","chatId":"chat","eventSequence":3,"sourceKind":"assistant","turn":1,"step":1,"usage":{"inputTokens":10,"outputTokens":5}}"#,
            r#"{"applicationId":"app","tenantId":"t1","userId":"u1","chatId":"chat","eventSequence":7,"sourceKind":"compaction","turn":2,"usage":{"inputTokens":10,"outputTokens":5}}"#,
            r#"{"applicationId":"app","tenantId":"t1","userId":"u1","chatId":"chat","eventSequence":8,"sourceKind":"compaction","usage":{"inputTokens":10,"outputTokens":5}}"#,
        ]
    );
    assert!(!records.concat().contains("secret"));
    // Only what is after the sequence asked for, and nothing without an
    // owner. A compaction started earlier still names its turn.
    let after = usage_records(&events, "chat", Some(&owner()), 6);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0]["turn"], json!(2));
    assert!(usage_records(&events, "chat", None, -1).is_empty());
}
