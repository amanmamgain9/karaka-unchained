//! The meter and its projections. Ported from dsh's
//! `token-meter/tests/token-meter.spec.ts`, `token-usage-projection.spec.ts`
//! and `context-breakdown-projection.spec.ts`, over logs written as v4
//! JSON and restored into a session.
//!
//! Not ported: route image and file pricing (`route-pricing.spec.ts`;
//! Karaka's providers price neither), `deriveTurnTokenUsage`
//! (`turn-usage.spec.ts`, a browser fold), the frozen-snapshot cases (a
//! measurement is an owned value), eager observation and service reload
//! (the meter catches up as it measures, and never unloads), and the
//! checkpoint restore and version cases (no projection cache yet).

use karaka_session::{Entry, Seq, Session, SessionId, SessionStore, StreamAccumulator, Time};
use karaka_session_projection::{ClientView, Projection};
use karaka_token_meter::{
    Baseline, ContextBreakdown, ContextBreakdownProjection, ContextPressure,
    ContextPressureProjection, TokenMeter, TokenUsageProjection, UsageBuckets, estimate_message,
    estimate_tools_tokens,
};
use serde_json::{Value, json};

/// A v4 log under construction, each event given the next seq.
#[derive(Default)]
struct Log(Vec<Value>);

impl Log {
    fn seq(&self) -> u64 {
        self.0.len() as u64
    }

    fn push(&mut self, mut event: Value) -> u64 {
        let seq = self.seq();
        event["seq"] = json!(seq);
        event["time"] = json!(seq + 1);
        self.0.push(event);
        seq
    }

    fn header(&mut self, model: &str, tools: Option<Value>) -> u64 {
        let mut header = json!({ "config": { "provider": "mock", "model": model } });
        if let Some(tools) = tools {
            header["tools"] = tools;
        }
        self.push(
            json!({ "type": "request/header", "data": { "header": header, "reason": "initial" } }),
        )
    }

    fn system(&mut self, text: &str) -> u64 {
        self.push(
            json!({ "type": "system/message", "surfaceOp": "append", "data": {
            "turn": 1, "step": 1,
            "message": { "id": "s", "role": "system", "content": [{ "type": "text", "text": text }],
                         "source": { "kind": "system-prompt" } } } }),
        )
    }

    fn replace_system(&mut self, node: u64, text: &str) -> u64 {
        self.push(json!({ "type": "system/message",
            "surfaceOp": { "op": "replace", "startSeq": node, "endSeq": node }, "sourceEventSeqs": [node],
            "data": { "turn": 1, "step": 1,
            "message": { "id": "s2", "role": "system", "content": [{ "type": "text", "text": text }],
                         "source": { "kind": "system-prompt" } } } }))
    }

    fn user(&mut self, text: &str) -> u64 {
        let seq = self.seq();
        self.push(
            json!({ "type": "user/message", "surfaceOp": "append", "data": {
            "id": format!("u{seq}"), "role": "user", "content": [{ "type": "text", "text": text }],
            "source": { "kind": "user" } } }),
        )
    }

    fn user_replacing(&mut self, start: u64, end: u64, seqs: &[u64], text: &str) -> u64 {
        let seq = self.seq();
        self.push(json!({ "type": "user/message",
            "surfaceOp": { "op": "replace", "startSeq": start, "endSeq": end }, "sourceEventSeqs": seqs,
            "data": { "id": format!("u{seq}"), "role": "user", "content": [{ "type": "text", "text": text }],
            "source": { "kind": "compact-checkpoint", "compactionId": "k" } } }))
    }

    fn summary(&mut self, start: u64, end: u64, seqs: &[u64], tokens: u64) -> u64 {
        self.push(json!({ "type": "compaction/summary", "data": {
            "compactionId": "k", "summary": [{ "type": "text", "text": "s" }],
            "shadowedRange": { "start": start, "end": end }, "shadowedSeqs": seqs,
            "shadowedTokenCount": tokens, "provider": "mock", "model": "m" } }))
    }

    /// A step whose request ran under `model` and answered `provider_text`;
    /// the durable message says `durable_text`.
    fn call(
        &mut self,
        turn: u64,
        step: u64,
        provider_text: &str,
        durable_text: &str,
        usage: Option<Value>,
    ) {
        self.push(json!({ "type": "step/start", "data": { "turn": turn, "step": step } }));
        let mut chunks = vec![
            json!({ "type": "block-start", "index": 0, "blockType": "text" }),
            json!({ "type": "text-delta", "index": 0, "text": provider_text }),
            json!({ "type": "block-end", "index": 0, "block": { "type": "text", "text": provider_text } }),
        ];
        if let Some(usage) = &usage {
            chunks.push(json!({ "type": "usage", "usage": usage }));
        }
        chunks.push(json!({ "type": "finish", "reason": { "kind": "stop" } }));
        let mut accumulator = StreamAccumulator::new();
        for (time, chunk) in chunks.into_iter().enumerate() {
            accumulator.push(Time(time as i64), chunk).unwrap();
        }
        let content = if durable_text.is_empty() {
            json!([])
        } else {
            json!([{ "type": "text", "text": durable_text }])
        };
        let mut data = json!({ "turn": turn, "step": step, "stream": accumulator.snapshot(),
            "message": { "id": format!("a{}", self.seq()), "role": "assistant", "content": content,
                         "source": { "kind": "model", "provider": "mock", "model": "m" } } });
        if let Some(usage) = usage {
            data["usage"] = usage;
        }
        self.push(json!({ "type": "assistant/message", "surfaceOp": "append", "data": data }));
        self.push(json!({ "type": "step/end", "data": { "turn": turn, "step": step } }));
    }

    fn entries(&self) -> Vec<Entry> {
        self.0
            .iter()
            .map(|row| {
                serde_json::from_value(row.clone()).unwrap_or_else(|error| panic!("{row}: {error}"))
            })
            .collect()
    }

    fn session(&self, store: &SessionStore, id: &str) -> Session {
        store.restore(SessionId::new(id), self.entries()).unwrap()
    }
}

fn text_tokens(role: &str, text: &str) -> u64 {
    estimate_message(role, &[json!({ "type": "text", "text": text })])
}

fn read_tool() -> Value {
    json!([{ "name": "read", "description": "read", "parameters": { "type": "object" } }])
}

#[test]
fn an_empty_session_measures_nothing() {
    let store = SessionStore::new();
    let session = Log::default().session(&store, "empty");
    let measured = TokenMeter::new().measure(&session, None).unwrap();
    assert_eq!(measured.baseline, Baseline::None);
    assert_eq!(
        (
            measured.total_tokens,
            measured.surface_tokens,
            measured.log_revision
        ),
        (0, 0, 0)
    );
    assert!(measured.nodes.is_empty());
}

#[test]
fn tools_the_system_node_and_the_surface_are_estimated_without_usage() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.header("m", Some(read_tool()));
    let system = log.system("system context");
    log.user("hello there");
    let session = log.session(&store, "estimated");
    let meter = TokenMeter::new();
    let measured = meter.measure(&session, None).unwrap();
    let surface = text_tokens("system", "system context") + text_tokens("user", "hello there");
    let tools = estimate_tools_tokens(Some(
        &serde_json::from_value(json!({
            "config": { "provider": "mock", "model": "m" }, "tools": read_tool()
        }))
        .unwrap(),
    ));
    assert!(tools > 0);
    assert_eq!(measured.baseline, Baseline::Estimated(tools + surface));
    assert_eq!(measured.surface_tokens, surface);
    assert_eq!(measured.total_tokens, tools + surface);
    assert_eq!(
        measured
            .nodes
            .iter()
            .map(|node| node.seq)
            .collect::<Vec<_>>(),
        [Seq(system), Seq(2)]
    );

    // The system node replaced in place keeps its position, at its new price.
    let mut log = log;
    log.replace_system(system, "a much longer system context than before");
    let session = log.session(&store, "estimated-2");
    let measured = meter.measure(&session, None).unwrap();
    assert_eq!(measured.nodes.len(), 2);
    assert_eq!(measured.nodes[0].seq, Seq(3));
    assert_eq!(
        measured.nodes[0].tokens,
        text_tokens("system", "a much longer system context than before")
    );

    // An override prices the envelope, never the surface.
    let other: karaka_session::RequestHeader =
        serde_json::from_value(json!({ "config": { "provider": "mock", "model": "other" } }))
            .unwrap();
    let overridden = meter.measure(&session, Some(&other)).unwrap();
    assert_eq!(overridden.nodes, measured.nodes);
    assert_eq!(overridden.total_tokens, measured.surface_tokens);
}

/// An image is priced by its reference's JSON, whether the session reads it
/// as an image or, malformed, keeps it as it was; its mark costs nothing.
#[test]
fn an_image_is_priced_by_its_json() {
    let attachment = json!({ "attachmentId": "photo-1", "mediaType": "image/png", "bytes": 3,
        "width": 320, "height": 200, "name": "wall.png", "later": 1 });
    let image = json!({ "type": "image", "attachment": attachment });
    let mut offloaded = image.clone();
    offloaded["offloaded"] = json!(true);
    let mut malformed = image.clone();
    malformed["attachment"]["width"] = json!(0);
    let price = |block: &Value| {
        let mut log = Log::default();
        log.push(
            json!({ "type": "user/message", "surfaceOp": "append", "data": {
            "id": "u", "role": "user", "content": [block], "source": { "kind": "user" } } }),
        );
        let store = SessionStore::new();
        let session = log.session(&store, "s");
        TokenMeter::new()
            .measure(&session, None)
            .unwrap()
            .surface_tokens
    };
    let json_tokens = |block: &Value| 4 + 4 + (block.to_string().len() as u64).div_ceil(4);
    assert_eq!(price(&image), json_tokens(&image));
    assert_eq!(price(&offloaded), json_tokens(&image));
    assert_eq!(price(&malformed), json_tokens(&malformed));
}

const USAGE: fn() -> Value = || json!({ "inputTokens": 20, "cacheReadTokens": 3, "cacheWriteTokens": 4, "outputTokens": 7, "reasoningTokens": 6 });

#[test]
fn provider_usage_anchors_a_matching_request_and_rewrites_are_signed() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.user("before");
    log.header("m", None);
    log.call(
        1,
        1,
        "short",
        "a much longer rewritten durable assistant answer",
        Some(USAGE()),
    );
    let session = log.session(&store, "usage");
    let measured = TokenMeter::new().measure(&session, None).unwrap();
    let Baseline::Usage { tokens, .. } = measured.baseline else {
        panic!("{:?}", measured.baseline);
    };
    // Disjoint buckets: reasoning is already output.
    assert_eq!(tokens, 34);
    assert!(measured.surface_delta_tokens > 0);
    assert_eq!(
        measured.total_tokens as i64,
        34 + measured.surface_delta_tokens
    );
}

#[test]
fn usage_below_the_heuristic_scale_gives_way_to_an_estimate() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.header("m", None);
    log.system("system context");
    let long = "abcd".repeat(512);
    log.call(
        1,
        1,
        &long,
        &long,
        Some(json!({ "inputTokens": 20, "outputTokens": 7 })),
    );
    let meter = TokenMeter::new();
    let anchored = meter.measure(&log.session(&store, "low"), None).unwrap();
    assert!(
        matches!(anchored.baseline, Baseline::Estimated(_)),
        "{:?}",
        anchored.baseline
    );
    // Shrinking the answer drives the delta below what usage alone covers,
    // and the total stays the whole estimate.
    let assistant = anchored.nodes[1].seq.0;
    log.user_replacing(assistant, assistant, &[assistant], "short");
    let shrunken = meter.measure(&log.session(&store, "low-2"), None).unwrap();
    assert!(27 + shrunken.surface_delta_tokens < 0);
    assert!(shrunken.total_tokens > 0);
    let other: karaka_session::RequestHeader =
        serde_json::from_value(json!({ "config": { "provider": "mock", "model": "different" } }))
            .unwrap();
    assert_eq!(
        shrunken.total_tokens,
        meter
            .measure(&log.session(&store, "low-3"), Some(&other))
            .unwrap()
            .total_tokens
    );
}

#[test]
fn without_usage_the_anchor_is_estimated_and_later_growth_is_a_delta() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.header("m", None);
    log.call(1, 1, "provider", "rewritten", None);
    let meter = TokenMeter::new();
    let session = log.session(&store, "no-usage");
    let anchored = meter.measure(&session, None).unwrap();
    assert!(matches!(anchored.baseline, Baseline::Estimated(_)));
    assert_eq!(anchored.surface_delta_tokens, 0);
    session
        .append(
            serde_json::from_value::<Entry>(json!({ "type": "user/message", "seq": 4, "time": 9,
            "surfaceOp": "append", "data": { "id": "later", "role": "user",
            "content": [{ "type": "text", "text": "later" }], "source": { "kind": "user" } } }))
            .unwrap()
            .event,
        )
        .unwrap();
    let advanced = meter.measure(&session, None).unwrap();
    assert_eq!(
        advanced.surface_delta_tokens,
        text_tokens("user", "later") as i64
    );
    assert_eq!(advanced.log_revision, 5);
}

#[test]
fn only_the_latest_matching_envelope_reuses_usage() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.header("first", None);
    log.call(1, 1, "one", "one", Some(USAGE()));
    log.header("second", None);
    log.call(
        1,
        2,
        "two",
        "two",
        Some(json!({ "inputTokens": 50, "outputTokens": 5 })),
    );
    let meter = TokenMeter::new();
    let session = log.session(&store, "switch");
    let measured = meter.measure(&session, None).unwrap();
    assert!(
        matches!(measured.baseline, Baseline::Usage { tokens: 55, .. }),
        "{:?}",
        measured.baseline
    );
    // The earlier envelope no longer anchors.
    let first: karaka_session::RequestHeader =
        serde_json::from_value(json!({ "config": { "provider": "mock", "model": "first" } }))
            .unwrap();
    let overridden = meter.measure(&session, Some(&first)).unwrap();
    assert!(matches!(overridden.baseline, Baseline::Estimated(_)));
    assert_eq!(overridden.surface_delta_tokens, 0);
}

#[test]
fn an_empty_assistant_anchor_prices_its_answer_at_zero() {
    let store = SessionStore::new();
    let mut log = Log::default();
    log.header("m", None);
    log.user("question");
    log.call(1, 1, "", "", None);
    let measured = TokenMeter::new()
        .measure(&log.session(&store, "empty-answer"), None)
        .unwrap();
    assert_eq!(measured.surface_tokens, text_tokens("user", "question"));
    assert_eq!(measured.total_tokens, text_tokens("user", "question"));
}

#[test]
fn a_bad_step_fails_the_same_way_every_time() {
    let store = SessionStore::new();
    let meter = TokenMeter::new();
    let mut log = Log::default();
    log.push(json!({ "type": "step/start", "data": { "turn": 1, "step": 1 } }));
    log.push(json!({ "type": "step/start", "data": { "turn": 1, "step": 2 } }));
    let session = log.session(&store, "steps");
    for _ in 0..2 {
        assert_eq!(
            meter.measure(&session, None).unwrap_err(),
            "token meter: step/start at seq 1 arrived before turn 1/step 1 ended"
        );
    }
    let mut log = Log::default();
    log.push(json!({ "type": "step/end", "data": { "turn": 1, "step": 1 } }));
    assert_eq!(
        meter
            .measure(&log.session(&store, "late-end"), None)
            .unwrap_err(),
        "token meter: step/end at seq 0 has no matching step/start event"
    );
}

/// Every state of `unit` over `entries`, folded from its init.
fn fold<P: Projection>(unit: &P, entries: &[Entry]) -> P::State
where
    P::State: Clone,
{
    let header = karaka_session::SessionHeader::new(SessionId::new("p"), 1);
    let mut state = unit.init(&header, 0);
    for entry in entries {
        if let Some(next) = unit.apply(&state, entry) {
            state = next;
        }
    }
    state
}

#[test]
fn token_usage_counts_each_attempt_once() {
    let mut log = Log::default();
    log.header("m", None);
    let unit = TokenUsageProjection;
    assert_eq!(
        unit.view(&fold(&unit, &log.entries())),
        UsageBuckets::default()
    );
    // A usage chunk and the same final usage count once; reasoning isn't
    // added on top of output.
    log.call(1, 1, "a", "a", Some(USAGE()));
    let view = unit.view(&fold(&unit, &log.entries()));
    assert_eq!(
        view,
        UsageBuckets {
            uncached_input_tokens: 20,
            output_tokens: 7,
            cache_read_tokens: 3,
            cache_write_tokens: 4
        }
    );
    // An attempt that failed keeps its streamed usage, and a retry adds its own.
    let mut accumulator = StreamAccumulator::new();
    accumulator
        .push(
            Time(0),
            json!({ "type": "usage", "usage": { "inputTokens": 5, "outputTokens": 1 } }),
        )
        .unwrap();
    log.push(json!({ "type": "step/start", "data": { "turn": 1, "step": 2 } }));
    log.push(json!({ "type": "assistant/attempt", "data": { "turn": 1, "step": 2, "stream": accumulator.snapshot() } }));
    log.push(json!({ "type": "llm/retry-started", "data": { "retryId": "r", "turn": 1, "step": 2, "retry": 1 } }));
    log.push(json!({ "type": "step/end", "data": { "turn": 1, "step": 2 } }));
    log.call(
        1,
        3,
        "b",
        "b",
        Some(json!({ "inputTokens": 5, "outputTokens": 2 })),
    );
    let view = unit.view(&fold(&unit, &log.entries()));
    assert_eq!((view.uncached_input_tokens, view.output_tokens), (30, 10));
}

#[test]
fn context_pressure_follows_the_newest_sample_and_the_surface_after_it() {
    let mut log = Log::default();
    let unit = ContextPressureProjection;
    assert_eq!(
        unit.view(&fold(&unit, &log.entries())),
        ContextPressure::default()
    );
    log.push(json!({ "type": "request/context", "data": { "provider": "mock", "model": "m", "contextWindow": 1000 } }));
    log.header("m", None);
    let first = log.user("hello");
    log.call(1, 1, "answer", "answer", Some(USAGE()));
    let view = unit.view(&fold(&unit, &log.entries()));
    // Prompt side only: no output.
    assert_eq!(
        view,
        ContextPressure {
            context_window: Some(1000),
            pressure_tokens: Some(27),
            projected_tokens: Some(27 + text_tokens("assistant", "answer"))
        }
    );
    // Growth, then a metered compaction, move the projection.
    let grown = log.user("a later question");
    let before = unit
        .view(&fold(&unit, &log.entries()))
        .projected_tokens
        .unwrap();
    assert_eq!(
        before,
        27 + text_tokens("assistant", "answer") + text_tokens("user", "a later question")
    );
    let shadowed = text_tokens("user", "hello") + text_tokens("assistant", "answer");
    log.summary(first, 4, &[first, 4], shadowed);
    log.user_replacing(first, 4, &[first, 4], "summary");
    let after = unit
        .view(&fold(&unit, &log.entries()))
        .projected_tokens
        .unwrap();
    assert_eq!(after, before - shadowed + text_tokens("user", "summary"));
    // A replacement with no claim folds at zero.
    log.user_replacing(grown, grown, &[grown], "x");
    assert_eq!(
        unit.view(&fold(&unit, &log.entries()))
            .projected_tokens
            .unwrap(),
        after
    );
    // A route with no capacity removes the older one.
    log.push(json!({ "type": "request/context", "data": { "provider": "mock", "model": "n" } }));
    assert_eq!(unit.view(&fold(&unit, &log.entries())).context_window, None);
}

#[test]
fn context_breakdown_splits_system_tools_and_messages() {
    let mut log = Log::default();
    let unit = ContextBreakdownProjection;
    assert_eq!(
        unit.view(&fold(&unit, &log.entries())),
        ContextBreakdown::default()
    );
    log.header("m", Some(read_tool()));
    let system = log.system("system prompt");
    let first = log.user("hello");
    log.call(1, 1, "answer", "answer", None);
    let tools = estimate_tools_tokens(Some(
        &serde_json::from_value(json!({
            "config": { "provider": "mock", "model": "m" }, "tools": read_tool()
        }))
        .unwrap(),
    ));
    let messages = text_tokens("user", "hello") + text_tokens("assistant", "answer");
    let view = unit.view(&fold(&unit, &log.entries()));
    assert_eq!(
        view,
        ContextBreakdown {
            system_tokens: text_tokens("system", "system prompt"),
            tools_tokens: tools,
            message_tokens: messages
        }
    );
    // A system rewrite in place keeps it out of the messages.
    log.replace_system(system, "a longer system prompt");
    let view = unit.view(&fold(&unit, &log.entries()));
    assert_eq!(
        view.system_tokens,
        text_tokens("system", "a longer system prompt")
    );
    assert_eq!(view.message_tokens, messages);
    // A metered compaction shrinks the messages.
    log.summary(first, 4, &[first, 4], messages);
    log.user_replacing(first, 4, &[first, 4], "summary");
    let view = unit.view(&fold(&unit, &log.entries()));
    assert_eq!(view.message_tokens, text_tokens("user", "summary"));
    // The figures agree with the meter's.
    let store = SessionStore::new();
    let measured = TokenMeter::new()
        .measure(&log.session(&store, "agree"), None)
        .unwrap();
    assert_eq!(
        measured.surface_tokens,
        view.system_tokens + view.message_tokens
    );
}

#[tokio::test]
async fn the_plugin_provides_the_meter_and_registers_the_three_units() {
    let runtime = karaka_kernel::Runtime::start(vec![
        Box::new(karaka_session::SessionsPlugin),
        Box::new(karaka_session_projection::SessionProjectionsPlugin),
        Box::new(karaka_token_meter::TokenMeterPlugin),
    ])
    .await
    .unwrap();
    let mut log = Log::default();
    log.header("m", None);
    log.call(1, 1, "a", "a", Some(USAGE()));
    let session = log.session(&runtime.get::<SessionStore>(), "plugged");
    let projections = runtime.get::<karaka_session_projection::SessionProjections>();
    let usage = projections
        .state_of::<TokenUsageProjection>(&session)
        .unwrap();
    assert_eq!(usage.totals.uncached_input_tokens, 20);
    assert!(
        projections
            .state_of::<ContextPressureProjection>(&session)
            .is_some()
    );
    assert!(
        projections
            .state_of::<ContextBreakdownProjection>(&session)
            .is_some()
    );
    let measured = runtime.get::<TokenMeter>().measure(&session, None).unwrap();
    assert!(matches!(
        measured.baseline,
        Baseline::Usage { tokens: 34, .. }
    ));
}
