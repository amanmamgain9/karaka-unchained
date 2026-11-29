//! The pruner, from dsh's `tool-result-pruner.spec.ts` and
//! `loader-composition.spec.ts`.
//!
//! Not ported: "preserves a logged image offload when pruning the same
//! result later" (`:79`), since Karaka's tools return no images to offload;
//! the frozen-object checks; and the loader's YAML shape, which the
//! binary's row covers (`karaka/src/plugins.rs`).

use std::sync::Arc;

use karaka_compaction_tool_result_pruner::{
    DEFAULTS, PRUNE_MARKER, ResolvedConfig, ToolResultPruner, ToolResultPrunerPlugin,
    code_point_length, resolve_config,
};
use karaka_kernel::Runtime;
use karaka_session::{ContentBlock, Entry, Seq, Session, SessionId, SessionStore, SessionsPlugin};
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_token_meter::{TokenMeter, TokenMeterPlugin};
use serde_json::{Value, json};

const SMALL: ResolvedConfig = ResolvedConfig {
    threshold_chars: 50,
    head_chars: 4,
    tail_chars: 3,
};

fn service(config: ResolvedConfig) -> ToolResultPruner {
    ToolResultPruner::new(config, Arc::new(TokenMeter::new()))
}

fn block(value: Value) -> ContentBlock {
    serde_json::from_value(value).unwrap()
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::text(text)
}

fn push(session: &Session, kind: &str, data: Value, surface: bool) -> Seq {
    let mut event =
        json!({ "type": kind, "seq": session.len(), "time": session.len() + 1, "data": data });
    if surface {
        event["surfaceOp"] = json!("append");
    }
    let entry: Entry = serde_json::from_value(event).unwrap();
    session.append(entry.event).unwrap()
}

/// dsh's `appendToolStep`: a closed turn whose one step calls `bash` and
/// gets `content`, with `extra` in the result's data.
fn tool_step(session: &Session, turn: u64, call: &str, content: Value, extra: Value) -> Seq {
    push(session, "turn/start", json!({ "turn": turn }), false);
    push(
        session,
        "step/start",
        json!({ "turn": turn, "step": 1 }),
        false,
    );
    push(
        session,
        "assistant/message",
        json!({ "turn": turn, "step": 1, "stream": [], "message": { "id": format!("a-{call}"),
                "role": "assistant", "content": [{ "type": "tool-call", "id": call, "name": "bash", "arguments": "{}" }],
                "source": { "kind": "model", "provider": "test-model", "model": "test-model" } } }),
        true,
    );
    push(
        session,
        "tool/call",
        json!({ "turn": turn, "step": 1, "callId": call, "name": "bash", "arguments": "{}" }),
        false,
    );
    let mut message = json!({ "id": format!("r-{call}"), "role": "tool",
        "source": { "kind": "tool", "callId": call }, "toolCallId": call, "content": content });
    if extra.get("error").is_some() {
        message["isError"] = json!(true);
    }
    let mut data = json!({ "turn": turn, "step": 1, "message": message });
    for (key, value) in extra.as_object().unwrap() {
        data[key] = value.clone();
    }
    let seq = push(session, "tool/result", data, true);
    push(
        session,
        "step/end",
        json!({ "turn": turn, "step": 1 }),
        false,
    );
    push(
        session,
        "turn/end",
        json!({ "turn": turn, "reason": { "kind": "completed" } }),
        false,
    );
    seq
}

fn session(store: &SessionStore, id: &str) -> Session {
    store.create(SessionId::new(id)).unwrap()
}

// --- configuration ---

/// dsh: "resolves detached immutable defaults and partial overrides"
/// (`:99`).
#[test]
fn defaults_and_partial_overrides_resolve() {
    assert_eq!(
        resolve_config(&json!({ "thresholdChars": 100, "headChars": 20, "tailChars": 10 })),
        Ok(ResolvedConfig {
            threshold_chars: 100,
            head_chars: 20,
            tail_chars: 10,
        })
    );
    assert_eq!(
        DEFAULTS,
        ResolvedConfig {
            threshold_chars: 8192,
            head_chars: 4096,
            tail_chars: 1024,
        }
    );
    assert_eq!(resolve_config(&json!({})), Ok(DEFAULTS));
    assert_eq!(
        resolve_config(&json!({ "headChars": 100 }))
            .unwrap()
            .head_chars,
        100
    );
}

/// dsh: "rejects stale keys, invalid scalars, and an output budget above
/// threshold" (`:109`), and the loader's stale key (`loader:65`).
#[test]
fn bad_budgets_are_refused_in_dshs_words() {
    for (config, message) in [
        (
            json!({ "thresholdChars": 0 }),
            "ToolResultPruneConfig: thresholdChars (0) must be a positive integer",
        ),
        (
            json!({ "headChars": -1 }),
            "ToolResultPruneConfig: headChars (-1) must be a non-negative integer",
        ),
        (
            json!({ "tailChars": 1.5 }),
            "ToolResultPruneConfig: tailChars (1.5) must be a non-negative integer",
        ),
        (
            json!({ "thresholdChars": 50, "headChars": 20, "tailChars": 20 }),
            "ToolResultPruneConfig: headChars + marker + tailChars (79) must be at most thresholdChars (50)",
        ),
        (
            json!({ "threshold": 10 }),
            "ToolResultPruneConfig: unknown key \"threshold\" (allowed: thresholdChars, headChars, tailChars)",
        ),
        (
            json!({ "maxChars": 100 }),
            "ToolResultPruneConfig: unknown key \"maxChars\" (allowed: thresholdChars, headChars, tailChars)",
        ),
    ] {
        assert_eq!(resolve_config(&config).unwrap_err(), message, "{config}");
    }
}

// --- the content transform ---

/// dsh: "measures text code points only and skips content within
/// threshold" (`:124`).
#[test]
fn only_text_is_measured_by_code_point() {
    let prune = service(SMALL);
    let blocks = [
        text("a😀b"),
        block(json!({ "type": "reasoning", "text": "not measured" })),
    ];
    assert_eq!(prune.measure_content(&blocks), 3);
    assert_eq!(prune.prune_content(&blocks), None);
    assert_eq!(code_point_length("a😀b"), 3);
}

/// dsh: "keeps configured head and tail without splitting surrogate pairs"
/// (`:135`).
#[test]
fn head_and_tail_are_kept_whole_code_points() {
    let prune = service(SMALL);
    let result = prune.prune_content(&[text(&"😀".repeat(60))]).unwrap();
    assert_eq!(
        result,
        [text(&format!(
            "{}{PRUNE_MARKER}{}",
            "😀".repeat(4),
            "😀".repeat(3)
        ))]
    );
    assert!(prune.measure_content(&result) <= 50);
}

/// dsh: "preserves non-text blocks and their relative ordering across
/// removed text" (`:147`).
#[test]
fn other_blocks_keep_their_places() {
    let prune = service(SMALL);
    let reasoning = block(json!({ "type": "reasoning", "text": "private-rich-block" }));
    let call =
        block(json!({ "type": "tool-call", "id": "nested", "name": "nested", "arguments": "{}" }));
    let result = prune
        .prune_content(&[
            text(&"A".repeat(40)),
            reasoning.clone(),
            text(&"B".repeat(30)),
            call.clone(),
            text(&"C".repeat(30)),
        ])
        .unwrap();
    assert_eq!(
        result,
        [
            text(&format!("AAAA{PRUNE_MARKER}")),
            reasoning,
            call,
            text("CCC")
        ]
    );
    assert!(prune.measure_content(&result) <= 50);
}

/// dsh: "supports zero-sized head and tail while still shrinking" (`:172`).
#[test]
fn a_zero_head_and_tail_leave_the_marker() {
    let prune = service(ResolvedConfig {
        threshold_chars: code_point_length(PRUNE_MARKER),
        head_chars: 0,
        tail_chars: 0,
    });
    let result = prune.prune_content(&[text(&"x".repeat(100))]).unwrap();
    assert_eq!(result, [text(PRUNE_MARKER)]);
    assert_eq!(
        prune.measure_content(&result),
        prune.config().threshold_chars
    );
}

// --- the session transaction ---

fn data_of(session: &Session, seq: Seq) -> Value {
    serde_json::to_value(&session.events()[seq.0 as usize]).unwrap()
}

/// dsh: "prunes a stable snapshot, preserves all data, and cites the
/// replaced result" (`:186`).
#[test]
fn a_pruned_result_keeps_its_data_and_cites_the_original() {
    let store = SessionStore::new();
    let session = session(&store, "preserve");
    let original_seq = tool_step(
        &session,
        1,
        "one",
        json!([{ "type": "text", "text": "x".repeat(100) }]),
        json!({ "error": { "name": "ExitError", "code": "EXIT_1" }, "meta": { "diff": ["a", "b"] },
                "futureField": { "nested": true }, "isError": true }),
    );
    push(&session, "turn/start", json!({ "turn": 2 }), false);
    let meter = Arc::new(TokenMeter::new());
    let prune = ToolResultPruner::new(SMALL, Arc::clone(&meter));
    let result = prune.prune_session(&session).unwrap();
    assert_eq!(result.pruned.len(), 1);
    assert!(result.chars_removed > 0);
    let entry = &result.pruned[0];
    assert_eq!(
        (
            entry.original_seq,
            entry.call_id.as_str(),
            entry.chars_before
        ),
        (original_seq, "one", 100)
    );
    assert!(entry.chars_after <= 50);

    let original = data_of(&session, original_seq);
    assert_eq!(
        original["data"]["message"]["content"],
        json!([{ "type": "text", "text": "x".repeat(100) }])
    );
    let replacement = data_of(&session, entry.replacement_seq);
    assert_eq!(replacement["type"], "tool/result");
    for key in ["turn", "step", "isError", "error", "meta", "futureField"] {
        assert_eq!(replacement["data"][key], original["data"][key], "{key}");
    }
    for key in ["source", "role", "toolCallId", "isError", "id"] {
        assert_eq!(
            replacement["data"]["message"][key], original["data"]["message"][key],
            "{key}"
        );
    }
    assert_eq!(
        replacement["surfaceOp"],
        json!({ "op": "replace", "startSeq": original_seq.0, "endSeq": original_seq.0 })
    );
    assert_eq!(replacement["sourceEventSeqs"], json!([original_seq.0]));
    assert!(!session.surface_nodes().contains(&original_seq));

    // The shadow price sits right before the replacement, priced by the
    // meter's own estimate of the shadowed message.
    let price = data_of(&session, Seq(entry.replacement_seq.0 - 1));
    let content: Vec<Value> = original["data"]["message"]["content"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        price,
        json!({ "type": "compaction/prune", "seq": entry.replacement_seq.0 - 1, "time": price["time"],
                "data": { "shadowedRange": { "start": original_seq.0, "end": original_seq.0 },
                          "shadowedSeqs": [original_seq.0],
                          "shadowedTokenCount": meter.estimate_message("tool", &content) } })
    );
    // The meter reads the log, prune and all.
    assert!(meter.measure(&session, None).is_ok());
}

/// dsh: "prunes multiple results, skips short ones, and converges in one
/// pass" (`:252`).
#[test]
fn a_pass_prunes_every_long_result_once() {
    let store = SessionStore::new();
    let session = session(&store, "multiple");
    tool_step(
        &session,
        1,
        "a",
        json!([{ "type": "text", "text": "A".repeat(100) }]),
        json!({}),
    );
    tool_step(
        &session,
        2,
        "b",
        json!([{ "type": "text", "text": "short" }]),
        json!({}),
    );
    tool_step(
        &session,
        3,
        "c",
        json!([{ "type": "text", "text": "C".repeat(80) }]),
        json!({}),
    );
    push(&session, "turn/start", json!({ "turn": 4 }), false);
    let prune = service(SMALL);
    let first = prune.prune_session(&session).unwrap();
    let second = prune.prune_session(&session).unwrap();
    assert_eq!(
        first
            .pruned
            .iter()
            .map(|entry| entry.call_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "c"]
    );
    assert_eq!(
        first.chars_removed,
        first
            .pruned
            .iter()
            .map(|entry| entry.chars_before - entry.chars_after)
            .sum::<u64>()
    );
    assert!(second.pruned.is_empty() && second.chars_removed == 0);
}

/// dsh: "replays to the identical pruned model messages" (`:268`).
#[test]
fn the_log_alone_replays_the_pruned_history() {
    let store = SessionStore::new();
    let session = session(&store, "replay");
    tool_step(
        &session,
        1,
        "a",
        json!([{ "type": "text", "text": "A".repeat(100) }]),
        json!({}),
    );
    push(&session, "turn/start", json!({ "turn": 2 }), false);
    service(SMALL).prune_session(&session).unwrap();
    let replay = SessionStore::new();
    let restored = replay
        .restore(SessionId::new("replay"), session.events())
        .unwrap();
    assert_eq!(restored.history(), session.history());
    assert_eq!(restored.surface_generation(), session.surface_generation());
}

/// The plugin provides the pruner over the meter, with its budgets.
/// (dsh: "loads and resolves the flat YAML plugin shape", `loader:24`.)
#[tokio::test]
async fn the_plugin_provides_the_pruner() {
    let config =
        resolve_config(&json!({ "thresholdChars": 100, "headChars": 20, "tailChars": 10 }))
            .unwrap();
    let runtime = Runtime::start(vec![
        Box::new(ToolResultPrunerPlugin::new(config)),
        Box::new(SessionsPlugin),
        Box::new(SessionProjectionsPlugin),
        Box::new(TokenMeterPlugin),
    ])
    .await
    .expect("the runtime starts");
    assert_eq!(runtime.get::<ToolResultPruner>().config(), config);
}
