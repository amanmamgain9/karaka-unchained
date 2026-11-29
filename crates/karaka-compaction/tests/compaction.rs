//! The compaction seam. The balance cases are dsh's
//! `compaction/tests/tool-pairing.spec.ts`; the log-only case is
//! `compaction.spec.ts`'s; the round trips follow the writers in
//! `compaction-basic` and the payloads `session-format-v4` admits.
//!
//! Not ported: the cache cases (repeated queries from cached balances,
//! reads counted on a fake session, a regressed entry count), since
//! balances are folded afresh here and a Karaka session is a concrete
//! type, so the corrupt-surface cases run on `cut_balances` instead; the
//! engine's registration and HMR cases (an engine is a port a plugin
//! provides, and plugins never unload); the cancellation-threading case,
//! which needs an engine (compaction-basic's).

use std::sync::{Arc, Mutex};

use karaka_compaction::{
    CHECKPOINT_KIND, CompactionEvent, CompactionId, CompactionStart, ShadowPrice, ShadowedRange,
    SummaryError, SummaryErrorHooks, SummaryErrorListener, SummaryErrorNext, checkpoint_of,
    compact_checkpoint_source, cut_balances, is_compact_checkpoint_source,
    tool_pairing_balanced_after, tool_pairing_balanced_before,
};
use karaka_session::{
    Entry, Extra, Passthrough, Seq, Session, SessionEvent, SessionId, SessionStore, UserSource,
    is_known_event_type,
};
use serde_json::{Value, json};

fn passthrough(kind: &str, data: Value) -> SessionEvent {
    SessionEvent::Passthrough(Passthrough {
        event_type: kind.into(),
        data,
        surface_op: None,
        source_event_seqs: None,
    })
}

/// `data` read as a `kind` event and written again: the same text.
fn round_trips(kind: &str, data: &str) {
    let parsed: Value = serde_json::from_str(data).unwrap();
    let event = CompactionEvent::from_event(&passthrough(kind, parsed))
        .unwrap()
        .unwrap_or_else(|error| panic!("{data}: {error}"));
    assert_eq!(event.event_type(), kind);
    assert_eq!(event.data().to_string(), data);
}

#[test]
fn the_four_events_round_trip_v4_json_in_dshs_order() {
    round_trips("compaction/start", r#"{"compactionId":"k1","turn":3}"#);
    round_trips(
        "compaction/start",
        r#"{"compactionId":"k1","sourceCommandId":"cmd","turn":null}"#,
    );
    round_trips(
        "compaction/summary",
        r#"{"compactionId":"k1","summary":[{"type":"text","text":"so far"}],"shadowedRange":{"start":16,"end":4},"shadowedSeqs":[16,2,3,4],"shadowedTokenCount":120,"provider":"deepseek","model":"deepseek-flash"}"#,
    );
    round_trips(
        "compaction/summary",
        r#"{"compactionId":"k1","sourceCommandId":"cmd","summary":[{"type":"text","text":"s"}],"rawOutput":[{"type":"reasoning","text":"r"},{"type":"text","text":"s"}],"llmStreamCall":true,"shadowedRange":{"start":1,"end":2},"shadowedSeqs":[1,2],"shadowedTokenCount":9,"provider":"p","model":"m","maxTokens":2000,"usage":{"inputTokens":10,"outputTokens":3}}"#,
    );
    round_trips("compaction/end", r#"{"compactionId":"k1","turn":3}"#);
    round_trips(
        "compaction/end",
        r#"{"compactionId":"k1","turn":null,"error":"summary failed: boom"}"#,
    );
    round_trips(
        "compaction/prune",
        r#"{"shadowedRange":{"start":7,"end":7},"shadowedSeqs":[7],"shadowedTokenCount":40}"#,
    );
    // A key this build doesn't know is kept, last.
    round_trips(
        "compaction/start",
        r#"{"compactionId":"k1","turn":1,"later":true}"#,
    );
    for kind in [
        "compaction/start",
        "compaction/summary",
        "compaction/end",
        "compaction/prune",
    ] {
        assert!(is_known_event_type(kind), "{kind}");
    }
}

#[test]
fn a_built_event_writes_dshs_order() {
    let start = CompactionEvent::Start(CompactionStart {
        compaction_id: CompactionId::new("k"),
        source_command_id: Some("c".into()),
        turn: None,
        extra: Extra::new(),
    });
    assert_eq!(
        start.data().to_string(),
        r#"{"compactionId":"k","sourceCommandId":"c","turn":null}"#
    );
    let SessionEvent::Passthrough(event) = start.to_event() else {
        panic!("a compaction event is a passthrough event");
    };
    assert_eq!(event.event_type, "compaction/start");
    assert!(event.surface_op.is_none());
}

#[test]
fn data_that_doesnt_fit_is_refused_and_other_events_are_none() {
    let refused = |kind: &str, data: Value| {
        CompactionEvent::from_event(&passthrough(kind, data))
            .unwrap()
            .unwrap_err()
    };
    assert!(
        refused("compaction/start", json!({ "compactionId": "k" }))
            .contains("missing field `turn`")
    );
    let summary = json!({ "compactionId": "k", "summary": [], "shadowedRange": { "start": 1, "end": 1 },
        "shadowedSeqs": [1], "shadowedTokenCount": 1, "provider": "p", "model": "m" });
    let mut no_raw = summary.clone();
    no_raw["llmStreamCall"] = json!(true);
    assert_eq!(
        refused("compaction/summary", no_raw),
        "compaction/summary: llmStreamCall requires rawOutput"
    );
    let mut false_call = summary.clone();
    false_call["llmStreamCall"] = json!(false);
    assert!(refused("compaction/summary", false_call).contains("llmStreamCall must be true"));
    let mut no_model = summary;
    no_model.as_object_mut().unwrap().remove("model");
    assert!(refused("compaction/summary", no_model).contains("missing field `model`"));
    assert!(CompactionEvent::from_event(&passthrough("llm/retry", json!({}))).is_none());
    assert!(CompactionEvent::from_event(&SessionEvent::turn_start(1)).is_none());
}

#[test]
fn a_shadow_price_is_read_from_its_three_fields() {
    let prune = passthrough(
        "compaction/prune",
        json!({ "shadowedRange": { "start": 7, "end": 9 }, "shadowedSeqs": [7, 9], "shadowedTokenCount": 40 }),
    );
    assert_eq!(
        ShadowPrice::of(&prune),
        Some(ShadowPrice {
            range: ShadowedRange {
                start: Seq(7),
                end: Seq(9)
            },
            seqs: vec![Seq(7), Seq(9)],
            tokens: 40,
        })
    );
    // A summary's other fields needn't read.
    let summary = passthrough(
        "compaction/summary",
        json!({ "shadowedRange": { "start": 1, "end": 1 }, "shadowedSeqs": [1], "shadowedTokenCount": 5 }),
    );
    assert_eq!(ShadowPrice::of(&summary).unwrap().tokens, 5);
    assert!(
        ShadowPrice::of(&passthrough(
            "compaction/start",
            json!({ "compactionId": "k", "turn": 1 })
        ))
        .is_none()
    );
}

#[test]
fn the_checkpoint_source_carries_its_compaction() {
    let id = CompactionId::new("tool-pairing-compaction");
    let source = compact_checkpoint_source(&id, None);
    let UserSource::Other(value) = &source else {
        panic!("a checkpoint is another producer's source");
    };
    assert_eq!(
        value.to_string(),
        r#"{"kind":"compact-checkpoint","compactionId":"tool-pairing-compaction"}"#
    );
    assert!(is_compact_checkpoint_source(&source));
    assert_eq!(checkpoint_of(&source).unwrap().compaction_id, id);
    let commanded = compact_checkpoint_source(&id, Some("cmd-1"));
    assert_eq!(
        checkpoint_of(&commanded)
            .unwrap()
            .source_command_id
            .as_deref(),
        Some("cmd-1")
    );
    assert!(!is_compact_checkpoint_source(&UserSource::user()));
    // The kind alone decides, as dsh's predicate reads it.
    assert!(is_compact_checkpoint_source(&UserSource::Other(
        json!({ "kind": CHECKPOINT_KIND })
    )));
    assert!(checkpoint_of(&UserSource::Other(json!({ "kind": CHECKPOINT_KIND }))).is_none());
}

/// A session of its own, with `events` appended live.
fn session(store: &SessionStore, id: &str, events: &[Value]) -> Session {
    let session = store.open_or_create(SessionId::new(id));
    for event in events {
        append(&session, event.clone());
    }
    session
}

fn append(session: &Session, mut event: Value) -> Seq {
    event["seq"] = json!(session.len());
    event["time"] = json!(session.len() + 1);
    let entry: Entry = serde_json::from_value(event).unwrap();
    session.append(entry.event).unwrap()
}

fn user(text: &str) -> Value {
    json!({ "type": "user/message", "surfaceOp": "append", "data": {
        "id": format!("u-{text}"), "role": "user", "content": [{ "type": "text", "text": text }],
        "source": { "kind": "user" } } })
}

fn assistant(calls: &[&str]) -> Value {
    let content: Vec<Value> = calls
        .iter()
        .map(|id| json!({ "type": "tool-call", "id": id, "name": "bash", "arguments": "{}" }))
        .collect();
    json!({ "type": "assistant/message", "surfaceOp": "append", "data": {
        "turn": 1, "step": 1, "stream": [],
        "message": { "id": "a", "role": "assistant", "content": content,
                     "source": { "kind": "model", "provider": "mock", "model": "mock" } } } })
}

fn result(call: &str) -> Value {
    json!({ "type": "tool/result", "surfaceOp": "append", "data": { "turn": 1, "step": 1, "message": {
        "id": format!("r-{call}"), "role": "tool", "source": { "kind": "tool", "callId": call },
        "toolCallId": call, "content": [] } } })
}

fn nodes(session: &Session) -> Vec<Seq> {
    session.surface_nodes()
}

#[test]
fn closed_and_open_single_call_steps() {
    let store = SessionStore::new();
    let closed = session(
        &store,
        "closed",
        &[user("go"), assistant(&["c1"]), result("c1")],
    );
    let [user_seq, call, done] = nodes(&closed)[..] else {
        panic!("three nodes");
    };
    let before = |seq| tool_pairing_balanced_before(&closed, seq).unwrap();
    let after = |seq| tool_pairing_balanced_after(&closed, seq).unwrap();
    assert!(before(user_seq) && after(user_seq));
    assert!(before(call) && !after(call));
    assert!(!before(done) && after(done));

    let open = session(&store, "open", &[assistant(&["open"])]);
    assert!(!tool_pairing_balanced_after(&open, nodes(&open)[0]).unwrap());
}

#[test]
fn every_result_of_a_multiple_call_message_is_needed() {
    let store = SessionStore::new();
    let session = session(
        &store,
        "multiple",
        &[assistant(&["c1", "c2"]), result("c1"), result("c2")],
    );
    let surface = nodes(&session);
    assert!(!tool_pairing_balanced_after(&session, surface[1]).unwrap());
    assert!(tool_pairing_balanced_after(&session, surface[2]).unwrap());
}

#[test]
fn neutral_nodes_inside_an_open_pair_are_unbalanced_and_free_ones_balanced() {
    let store = SessionStore::new();
    let mid = session(
        &store,
        "mid",
        &[assistant(&["c1"]), user("background update"), result("c1")],
    );
    let update = nodes(&mid)[1];
    assert!(!tool_pairing_balanced_before(&mid, update).unwrap());
    assert!(!tool_pairing_balanced_after(&mid, update).unwrap());
    let free = session(&store, "free", &[user("idle injection")]);
    let node = nodes(&free)[0];
    assert!(tool_pairing_balanced_before(&free, node).unwrap());
    assert!(tool_pairing_balanced_after(&free, node).unwrap());
}

#[test]
fn a_replacement_rebuilds_and_removed_seqs_are_refused() {
    let store = SessionStore::new();
    let session = session(
        &store,
        "replace",
        &[user("go"), assistant(&["c1"]), result("c1")],
    );
    let surface = nodes(&session);
    let stale = surface[2];
    assert!(tool_pairing_balanced_after(&session, stale).unwrap());
    let source = compact_checkpoint_source(&CompactionId::new("tool-pairing-compaction"), None);
    let UserSource::Other(source) = source else {
        unreachable!()
    };
    let seqs: Vec<u64> = surface.iter().map(|seq| seq.0).collect();
    append(
        &session,
        json!({ "type": "user/message",
            "surfaceOp": { "op": "replace", "startSeq": surface[0], "endSeq": stale }, "sourceEventSeqs": seqs,
            "data": { "id": "checkpoint", "role": "user", "content": [{ "type": "text", "text": "checkpoint" }],
                      "source": source } }),
    );
    let checkpoint = nodes(&session)[0];
    assert!(tool_pairing_balanced_before(&session, checkpoint).unwrap());
    assert!(tool_pairing_balanced_after(&session, checkpoint).unwrap());
    // The checkpoint reads back as one.
    let SessionEvent::UserMessage { message, .. } = &session.events()[checkpoint.0 as usize].event
    else {
        panic!("the checkpoint is a user message");
    };
    assert!(is_compact_checkpoint_source(&message.source));
    for check in [tool_pairing_balanced_before, tool_pairing_balanced_after] {
        assert_eq!(
            check(&session, stale).unwrap_err(),
            format!("tool-pairing balance: surface seq {stale} not found")
        );
    }
}

#[test]
fn a_missing_seq_is_refused_even_on_an_empty_surface() {
    let store = SessionStore::new();
    let session = session(&store, "missing", &[]);
    for check in [tool_pairing_balanced_before, tool_pairing_balanced_after] {
        assert_eq!(
            check(&session, Seq(999)).unwrap_err(),
            "tool-pairing balance: surface seq 999 not found"
        );
    }
    append(&session, user("first node"));
    assert!(tool_pairing_balanced_after(&session, nodes(&session)[0]).unwrap());
}

#[test]
fn a_corrupt_surface_is_refused() {
    // An orphan result, whether it is the whole surface or a later tail.
    let entry = |value: Value| -> Entry { serde_json::from_value(value).unwrap() };
    let orphan = {
        let mut value = result("orphan");
        value["seq"] = json!(0);
        value["time"] = json!(1);
        entry(value)
    };
    let events = [orphan];
    let error = cut_balances(&[Seq(0)], |seq| events.get(seq.0 as usize)).unwrap_err();
    assert_eq!(
        error,
        "tool-pairing balance: tool/result at surface seq 0 has no matching tool-call (corrupt surface)"
    );
    // A surface seq with no event, or one that indexes another seq's.
    let head = {
        let mut value = user("head");
        value["seq"] = json!(99);
        value["time"] = json!(1);
        entry(value)
    };
    let events = [head];
    for seq in [Seq(1), Seq(0)] {
        assert_eq!(
            cut_balances(&[seq], |seq| events.get(seq.0 as usize)).unwrap_err(),
            format!(
                "tool-pairing balance: surface seq {seq} has no matching session event (corrupt surface)"
            )
        );
    }
}

#[test]
fn compaction_events_are_log_only() {
    let store = SessionStore::new();
    let session = session(&store, "log-only", &[user("before")]);
    let start = CompactionEvent::from_event(&passthrough(
        "compaction/start",
        json!({ "compactionId": "k", "turn": null }),
    ))
    .unwrap()
    .unwrap();
    let seq = session.append(start.to_event()).unwrap();
    assert_eq!(nodes(&session).len(), 1);
    assert!(!nodes(&session).contains(&seq));
    let read = CompactionEvent::from_event(&session.events()[seq.0 as usize].event)
        .unwrap()
        .unwrap();
    assert_eq!(read, start);
}

/// A listener that notes its name, and recovers when told to.
struct Note {
    name: &'static str,
    heard: Arc<Mutex<Vec<String>>>,
    recovers: bool,
}

impl SummaryErrorListener for Note {
    fn recover(&self, failure: &SummaryError<'_>, next: SummaryErrorNext<'_>) -> bool {
        self.heard.lock().unwrap().push(format!(
            "{}:{}:{}",
            self.name, failure.session, failure.error
        ));
        self.recovers || next.run()
    }
}

#[test]
fn the_summary_error_chain_runs_in_order_until_one_recovers() {
    let hooks = SummaryErrorHooks::new();
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let error: Box<dyn std::error::Error + Send + Sync> = "image too large".into();
    let id = SessionId::new("s");
    let failure = SummaryError {
        session: &id,
        source_event_seqs: &[Seq(1), Seq(2)],
        error: error.as_ref(),
        cancel: None,
    };
    // Nobody listening: not recovered.
    assert!(!hooks.recover(&failure));
    let note = |name, recovers| {
        Arc::new(Note {
            name,
            heard: Arc::clone(&heard),
            recovers,
        })
    };
    let first = hooks.listen(note("first", false));
    let _second = hooks.listen(note("second", true));
    let _third = hooks.listen(note("third", true));
    assert!(hooks.recover(&failure));
    assert_eq!(
        *heard.lock().unwrap(),
        ["first:s:image too large", "second:s:image too large"]
    );
    first.remove();
    heard.lock().unwrap().clear();
    assert!(hooks.recover(&failure));
    assert_eq!(*heard.lock().unwrap(), ["second:s:image too large"]);
}

#[tokio::test]
async fn the_plugin_provides_the_hooks() {
    let runtime =
        karaka_kernel::Runtime::start(vec![Box::new(karaka_compaction::CompactionHooksPlugin)])
            .await
            .unwrap();
    let hooks = runtime.get::<SummaryErrorHooks>();
    let id = SessionId::new("s");
    let error: Box<dyn std::error::Error + Send + Sync> = "x".into();
    assert!(!hooks.recover(&SummaryError {
        session: &id,
        source_event_seqs: &[],
        error: error.as_ref(),
        cancel: None
    }));
}
