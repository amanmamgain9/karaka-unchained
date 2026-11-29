//! The basic engine, from dsh's `compaction-basic.spec.ts`: "pressure
//! measurement and retention" (`:578-943`), "compaction region transaction"
//! (`:1025-1322`) and "default one-shot summarizer" (`:1386-1673`); and the
//! lock cases of `manual-compaction.spec.ts` that hold for a region
//! (`:448-517`).
//!
//! Sessions are built live, event by event, as dsh's fixtures are. The
//! summarizer is a fake of one's own, as dsh's `TestCompactionEngine`
//! overrides `summarize`, except where the model call itself is tested.
//!
//! Not ported, each for a reason:
//! - cancellation forwarded to the model-info lookup (`:605`): the lookup
//!   is synchronous here;
//! - the envelope from the header rather than the agent's options
//!   (`:813`): Karaka takes the route from the agent (see
//!   `Agent::request_target`);
//! - the cases that spy on the meter or `compactRegion` (`:852`, `:1189`);
//! - non-`Error` failures (`:1224`), frozen messages, the `llm/stream`
//!   re-route (`:1556`), and image output (`:1641`, `:1659`): no Rust
//!   counterpart;
//! - the tool-result pruner's cases (`:945-1023`), which come with it.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use common::*;
use karaka_agent::{Agent, cancellation};
use karaka_compaction::{
    CompactionEngine, CompactionEvent, CompactionTrigger, SummaryError, SummaryErrorListener,
    SummaryErrorNext, is_compact_checkpoint_source,
};
use karaka_compaction_basic::{
    BasicCompactionEngine, COMPACTION_INSTRUCTION, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG,
    SummarizationInput, SummarizeError, Summarizer, SummaryCall, SummaryFuture, resolve_config,
    select_compactable_range, summarize_with_model,
};
use karaka_model::{
    Block, ErrorKind, FinishReason, Message, Model, ModelError, ModelRegistry, ToolCall, Usage,
};
use karaka_session::{
    CancelCause, ContentBlock, Seq, Session, SessionEvent, SessionId, SessionStore, TokenUsage,
};
use serde_json::{Value, json};

// --- pressure measurement and retention ---

#[tokio::test]
async fn skips_when_no_request_has_been_routed() {
    let setup = service(pressure_config(), Some(1_000));
    let session = setup.sessions.create(SessionId::new("headerless")).unwrap();
    push(&session, "turn/start", json!({ "turn": 1 }), false);
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Ok(None)
    );
    assert!(setup.fake.calls().is_empty());
}

#[tokio::test]
async fn meters_an_unlisted_model_when_its_route_states_a_window() {
    let setup = service(pressure_config(), Some(1_000));
    setup
        .models
        .register("unlisted-provider", Windowed::new(Some(1_000)))
        .unwrap();
    let session = conversation(&setup, 4, None, None);
    let (_switch, cancel) = cancellation();
    let unlisted = agent(&session, Some(("unlisted-provider", "unlisted-model")));
    let result = setup
        .engine
        .compact_if_needed(&unlisted, CompactionTrigger::Pressure, &cancel)
        .await
        .unwrap();
    assert!(result.is_some());
}

/// dsh: "re-resolves capacity after a same-model-id provider switch in
/// one session" (`:617`).
#[tokio::test]
async fn re_resolves_the_window_after_a_route_switch() {
    let models = Arc::new(ModelRegistry::new());
    models
        .register("large", Windowed::new(Some(10_000)))
        .unwrap();
    models
        .register("small", Windowed::new(Some(1_000)))
        .unwrap();
    let setup = with_models(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.5, "retainRatio": 0.1 }),
        models,
        true,
    );
    let session = conversation(&setup, 4, None, None);
    let (_switch, cancel) = cancellation();
    let switching = agent(&session, Some(("large", "shared-id")));
    let large = setup
        .engine
        .compact_if_needed(&switching, CompactionTrigger::Pressure, &cancel)
        .await
        .unwrap();
    assert!(large.is_none());
    let switching = agent(&session, Some(("small", "shared-id")));
    let small = setup
        .engine
        .compact_if_needed(&switching, CompactionTrigger::Pressure, &cancel)
        .await
        .unwrap();
    assert!(small.is_some());
}

/// dsh: "gates pressure on the reserve the routed envelope records"
/// (`:645`).
#[tokio::test]
async fn gates_pressure_on_the_reserve_the_header_records() {
    let setup = service(
        json!({ "auto": false, "thresholdRatio": 0.8, "retainRatio": 0.1 }),
        Some(1_000),
    );
    let session = conversation(&setup, 4, None, None);
    let measured = setup.meter.measure(&session, None).unwrap().total_tokens;
    assert!(measured < 800, "{measured}");
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Ok(None)
    );
    push(
        &session,
        "request/header",
        header(
            json!({ "config": { "provider": MODEL, "model": MODEL, "maxTokens": 1_000 - measured + 1 } }),
            "change",
        ),
        false,
    );
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
}

/// dsh: "falls back to the adapter request cap when the envelope records
/// no reserve" (`:665`).
#[tokio::test]
async fn falls_back_to_the_routes_default_limit_without_a_reserve() {
    let models = Arc::new(ModelRegistry::new());
    let probe = with_models(json!({}), Arc::new(ModelRegistry::new()), true);
    let measured = {
        let session = conversation(&probe, 4, None, None);
        probe.meter.measure(&session, None).unwrap().total_tokens
    };
    models
        .register(
            MODEL,
            Arc::new(Windowed {
                window: Some(1_000),
                default_max_tokens: Some(u32::try_from(1_000 - measured + 1).unwrap()),
                replies: Mutex::new(VecDeque::new()),
                requests: Mutex::new(Vec::new()),
            }),
        )
        .unwrap();
    let setup = with_models(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.8, "retainRatio": 0.1 }),
        models,
        true,
    );
    let session = conversation(&setup, 4, None, None);
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
}

/// dsh: "requires capacity only for proactive pressure, not
/// provider-confirmed overflow" (`:683`).
#[tokio::test]
async fn needs_a_window_only_for_pressure() {
    let setup = service(pressure_config(), None);
    let session = conversation(&setup, 4, None, None);
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Err("compaction-basic: no context capacity for test-model/test-model; configure contextWindow on that adapter model".into())
    );
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::ContextOverflow)
            .await
            .unwrap()
            .is_some()
    );
}

/// dsh: "declines forced overflow when the whole surface is one
/// indivisible tool pair" (`:707`).
#[tokio::test]
async fn declines_an_overflow_when_the_surface_is_one_tool_pair() {
    let setup = service(pressure_config(), Some(1_000));
    let session = single_tool_pair(&setup, "single-tool-pair", true);
    let generation = session.surface_generation();
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::ContextOverflow).await,
        Ok(None)
    );
    assert_eq!(session.surface_generation(), generation);
    assert!(events_of(&session, "compaction/start").is_empty());
}

/// dsh: "does nothing below threshold and compacts a priced head above
/// threshold" (`:748`).
#[tokio::test]
async fn does_nothing_below_the_threshold_and_compacts_the_head_above_it() {
    let setup = service(pressure_config(), Some(1_000));
    let short = conversation(&setup, 2, None, None);
    assert_eq!(
        compact_if_needed(&setup, &short, CompactionTrigger::Pressure).await,
        Ok(None)
    );

    let session = conversation(&setup, 4, None, None);
    let head = session.surface_nodes()[0];
    let result = compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.shadowed_seqs[0], head);
    assert!(result.shadowed_seqs.len() > 2);
    assert!(session.surface_nodes().len() < 8);
    // The bracket, in the open turn.
    assert_eq!(events_of(&session, "compaction/start")[0]["turn"], 5);
    assert_eq!(events_of(&session, "compaction/end")[0]["turn"], 5);
}

/// dsh: "starts the range after a system head and keeps that node at
/// surface position 0" (`:761`).
#[tokio::test]
async fn starts_after_a_system_prompt_and_keeps_it_at_node_0() {
    let setup = service(pressure_config(), Some(1_000));
    let session = conversation(&setup, 4, None, Some("SYSTEM HEAD"));
    let nodes = session.surface_nodes();
    let (head, first_user) = (nodes[0], nodes[1]);
    let measured = setup.meter.measure(&session, None).unwrap();
    assert_eq!(
        select_compactable_range(&session, &measured, 180)
            .unwrap()
            .map(|range| range.0),
        Some(first_user)
    );

    let result = compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
        .await
        .unwrap()
        .unwrap();
    assert!(!result.shadowed_seqs.contains(&head));
    assert_eq!(result.shadowed_seqs[0], first_user);
    assert_eq!(session.surface_nodes()[0], head);
    assert_eq!(session.history().system.as_deref(), Some("SYSTEM HEAD"));
    // The summarizer replayed the prompt once, ahead of the span.
    let (input, _) = &setup.fake.calls()[0];
    assert_eq!(input.history.system.as_deref(), Some("SYSTEM HEAD"));
}

/// dsh: "declines when only the system head precedes the retained tail"
/// (`:784`).
#[tokio::test]
async fn declines_when_only_the_system_prompt_precedes_the_tail() {
    let setup = service(pressure_config(), Some(1_000));
    let session = conversation(&setup, 1, None, Some("SYSTEM HEAD"));
    let priced = setup.meter.measure(&session, None).unwrap();
    assert_eq!(priced.nodes.len(), 3);
    let tail = priced.nodes[1].tokens + priced.nodes[2].tokens;
    assert_eq!(select_compactable_range(&session, &priced, tail), Ok(None));
}

/// dsh: "counts the durable routed request envelope without putting it on
/// the surface" (`:793`).
#[tokio::test]
async fn counts_the_headers_tools_without_putting_them_on_the_surface() {
    let setup = service(
        json!({ "auto": false, "thresholdRatio": 0.9, "retainTokens": 50 }),
        Some(1_000),
    );
    let session = conversation(&setup, 2, Some(&"x".repeat(600)), None);
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Ok(None)
    );
    push(
        &session,
        "request/header",
        header(
            json!({ "config": { "provider": MODEL, "model": MODEL },
                    "tools": [{ "name": "bulk", "description": "s".repeat(2_000), "parameters": { "type": "object" } }] }),
            "resume",
        ),
        false,
    );
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
}

/// dsh: "declines when envelope pressure is high but the surface has no
/// compactable range" (`:833`).
#[tokio::test]
async fn declines_high_header_pressure_with_nothing_to_compact() {
    let setup = service(pressure_config(), Some(1_000));
    let bulk = json!({ "config": { "provider": MODEL, "model": MODEL },
                       "tools": [{ "name": "bulk", "description": "x".repeat(100_000), "parameters": { "type": "object" } }] });
    let empty = setup.sessions.create(SessionId::new("empty")).unwrap();
    push(&empty, "turn/start", json!({ "turn": 1 }), false);
    push(
        &empty,
        "request/header",
        header(bulk.clone(), "initial"),
        false,
    );
    assert_eq!(
        compact_if_needed(&setup, &empty, CompactionTrigger::Pressure).await,
        Ok(None)
    );

    let retained = conversation(&setup, 1, None, None);
    push(&retained, "request/header", header(bulk, "resume"), false);
    assert_eq!(
        compact_if_needed(&setup, &retained, CompactionTrigger::Pressure).await,
        Ok(None)
    );
}

/// dsh: "bounds retries when a shrinking checkpoint remains above
/// threshold" (`:863`).
#[tokio::test]
async fn bounds_retries_while_pressure_stays_above_the_threshold() {
    let setup = service(
        json!({ "auto": false, "compactionRetries": 0, "thresholdRatio": 0.3, "retainTokens": 180 }),
        Some(1_000),
    );
    *setup.fake.summary.lock().unwrap() = (0..7)
        .map(|index| ContentBlock::text(format!("summary {index}")))
        .collect();
    let session = conversation(&setup, 4, None, None);
    let error = compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
        .await
        .unwrap_err();
    assert!(
        error.starts_with("compaction still above threshold after 1 compaction attempts ("),
        "{error}"
    );
}

/// dsh: "rounds a retention cut head-ward to preserve tool-call/result
/// pairing" (`:879`).
#[tokio::test]
async fn rounds_a_cut_head_ward_to_keep_tool_pairs_whole() {
    let setup = service(
        json!({ "auto": false, "thresholdRatio": 0.8, "retainTokens": 80 }),
        Some(4_000),
    );
    let session = tool_conversation(&setup);
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
    let mut calls: Vec<String> = Vec::new();
    for message in session.history().messages {
        for block in message.content {
            match block {
                Block::ToolCall(call) => calls.push(call.id),
                Block::ToolResult(result) => assert!(calls.contains(&result.call_id)),
                _ => {}
            }
        }
    }
}

/// dsh: "rejects a priced surface that is not the current positional
/// surface" (`:899`) and "declines when rounding a cut would consume the
/// only tool pair" (`:909`).
#[tokio::test]
async fn selection_checks_its_measurement_and_keeps_the_only_pair() {
    let setup = service(pressure_config(), Some(1_000));
    let session = conversation(&setup, 2, None, None);
    let mut priced = setup.meter.measure(&session, None).unwrap();
    priced.nodes.remove(0);
    assert_eq!(
        select_compactable_range(&session, &priced, 1),
        Err("compaction: token-meter surface does not match the current session surface".into())
    );

    let pair = single_tool_pair(&setup, "one-tool-pair", false);
    let priced = setup.meter.measure(&pair, None).unwrap();
    assert_eq!(select_compactable_range(&pair, &priced, 1), Ok(None));
}

// --- the region transaction ---

/// dsh: "lands a framed, replayable checkpoint with exact source seqs and
/// token price" (`:1026`).
#[tokio::test]
async fn lands_a_framed_replayable_checkpoint() {
    let setup = service(json!({}), Some(1_000));
    *setup.fake.raw_output.lock().unwrap() = Some(vec![
        serde_json::from_value(json!({ "type": "reasoning", "text": "private compact thought" }))
            .unwrap(),
        ContentBlock::text("small checkpoint"),
    ]);
    *setup.fake.usage.lock().unwrap() =
        Some(serde_json::from_value(json!({ "inputTokens": 40, "outputTokens": 5 })).unwrap());
    let session = conversation(&setup, 3, None, None);
    let before = session.surface_nodes();
    let result = region(&setup, &session, before[0], before[3])
        .await
        .unwrap();

    assert_eq!(result.shadowed_seqs, before[..4]);
    assert!(result.shadowed_token_count > 0);
    let (input, _) = &setup.fake.calls()[0];
    assert!(texts(&input.history).contains("fixture user 1"));
    let summary = events_of(&session, "compaction/summary").pop().unwrap();
    assert_eq!(
        summary["shadowedSeqs"],
        json!(
            result
                .shadowed_seqs
                .iter()
                .map(|seq| seq.0)
                .collect::<Vec<_>>()
        )
    );
    assert_eq!(summary["shadowedTokenCount"], result.shadowed_token_count);
    assert_eq!(summary["provider"], "summary-provider");
    assert_eq!(summary["model"], "summary-model");
    assert_eq!(summary["maxTokens"], 123);
    assert_eq!(
        summary["rawOutput"],
        json!([{ "type": "reasoning", "text": "private compact thought" },
               { "type": "text", "text": "small checkpoint" }])
    );
    assert_eq!(
        summary["usage"],
        json!({ "inputTokens": 40, "outputTokens": 5 })
    );
    assert!(summary.get("llmStreamCall").is_none());
    // The bracket's seqs, and the checkpoint citing the start, the summary
    // and every shadowed node.
    let events = session.events();
    assert_eq!(
        events[result.start_seq.0 as usize].event.event_type(),
        "compaction/start"
    );
    assert_eq!(
        events[result.end_seq.0 as usize].event.event_type(),
        "compaction/end"
    );
    let checkpoint = serde_json::to_value(&events[result.end_seq.0 as usize - 1]).unwrap();
    let mut cited = vec![result.start_seq.0, result.summary_seq.0];
    cited.extend(result.shadowed_seqs.iter().map(|seq| seq.0));
    assert_eq!(checkpoint["sourceEventSeqs"], json!(cited));
    let SessionEvent::UserMessage { message, .. } = &events[result.end_seq.0 as usize - 1].event
    else {
        panic!("the checkpoint is a user message");
    };
    assert!(is_compact_checkpoint_source(&message.source));
    assert_eq!(
        message.source,
        karaka_compaction::compact_checkpoint_source(&result.compaction_id, None)
    );

    let head = &session.history().messages[0];
    let Block::Text(first) = &head.content[0] else {
        panic!("text first");
    };
    assert!(first.contains(SUMMARY_OPEN_TAG), "{first}");
    assert_eq!(
        head.content.last(),
        Some(&Block::Text(SUMMARY_CLOSE_TAG.into()))
    );
    // The log alone gives the same history.
    let replay = SessionStore::new();
    replay
        .restore(SessionId::new("replay"), session.events())
        .unwrap();
    assert_eq!(
        replay.history(&SessionId::new("replay")).unwrap(),
        session.history()
    );
    // A compaction event reads back typed.
    let typed = CompactionEvent::from_event(&events[result.summary_seq.0 as usize].event);
    assert!(matches!(typed, Some(Ok(CompactionEvent::Summary(_)))));
}

/// dsh: "replays the system head and latest routed tools so the
/// summarizer reuses the cache" (`:1066`).
#[tokio::test]
async fn replays_the_system_prompt_and_the_headers_tools() {
    let setup = service(json!({}), Some(1_000));
    let session = conversation(&setup, 3, None, Some("CONVERSATION SYSTEM"));
    let tools =
        json!([{ "name": "do_thing", "description": "d", "parameters": { "type": "object" } }]);
    push(
        &session,
        "request/header",
        header(
            json!({ "config": { "provider": MODEL, "model": MODEL }, "tools": tools }),
            "resume",
        ),
        false,
    );
    let nodes = session.surface_nodes();
    let prefix = session.history_of(&nodes[..3]);
    region(&setup, &session, nodes[1], nodes[2]).await.unwrap();
    let (input, _) = &setup.fake.calls()[0];
    assert_eq!(input.history, prefix);
    assert_eq!(input.tools, Some(tools.as_array().unwrap().clone()));
}

/// dsh: "omits the summarizer system prompt for an empty system head or a
/// system-less surface" (`:1082`).
#[tokio::test]
async fn sends_no_system_prompt_for_an_empty_one_or_none() {
    let setup = service(json!({}), Some(1_000));
    let empty = conversation(&setup, 3, None, Some(""));
    let nodes = empty.surface_nodes();
    region(&setup, &empty, nodes[1], nodes[2]).await.unwrap();
    let headless = conversation(&setup, 3, None, None);
    let headless_nodes = headless.surface_nodes();
    region(&setup, &headless, headless_nodes[0], headless_nodes[1])
        .await
        .unwrap();
    for (input, _) in setup.fake.calls() {
        assert_eq!(input.history.system, None);
        assert_eq!(input.history.messages[0].role, karaka_model::Role::User);
    }
    assert_eq!(empty.surface_nodes()[0], nodes[0]);
}

/// dsh: "surfaces the session rejection of a range that covers the system
/// head" (`:1099`).
#[tokio::test]
async fn the_session_refuses_a_range_over_the_system_prompt() {
    let setup = service(json!({}), Some(1_000));
    let session = conversation(&setup, 3, None, Some("PROTECTED SYSTEM"));
    let nodes = session.surface_nodes();
    let error = region(&setup, &session, nodes[0], nodes[3])
        .await
        .unwrap_err();
    assert!(error.contains("node 0 holds the system prompt"), "{error}");
    assert_eq!(session.surface_nodes(), nodes);
    let end = events_of(&session, "compaction/end").pop().unwrap();
    assert_eq!(end["error"], error);
}

/// dsh: "rejects start missing", "rejects end missing" and "rejects
/// reversed and tool-unbalanced positional boundaries" (`:1114-1147`).
#[tokio::test]
async fn refuses_missing_reversed_and_unbalanced_ends() {
    let setup = service(json!({}), Some(1_000));
    let plain = conversation(&setup, 2, None, None);
    let nodes = plain.surface_nodes();
    assert_eq!(
        region(&setup, &plain, Seq(9_001), nodes[1]).await,
        Err("compactRegion: start seq 9001 not found in surface".into())
    );
    assert_eq!(
        region(&setup, &plain, nodes[0], Seq(9_002)).await,
        Err("compactRegion: end seq 9002 not found in surface".into())
    );
    let reversed = region(&setup, &plain, nodes[2], nodes[1])
        .await
        .unwrap_err();
    assert!(reversed.contains("is after end"), "{reversed}");

    let tools = tool_conversation(&setup);
    let nodes = tools.surface_nodes();
    assert_eq!(
        region(&setup, &tools, nodes[2], nodes[4]).await,
        Err(format!(
            "compactRegion: start seq {} is not a balanced boundary (would split a step's tool-call/result pair)",
            nodes[2]
        ))
    );
    assert_eq!(
        region(&setup, &tools, nodes[0], nodes[1]).await,
        Err(format!(
            "compactRegion: end seq {} is not a balanced boundary (would split a step, or the step is still open)",
            nodes[1]
        ))
    );
    // Nothing was opened for any of them.
    assert!(events_of(&plain, "compaction/start").is_empty());
}

/// dsh: "requires an open turn and an idle compaction bracket" (`:1149`)
/// and "rejects a session with no turn boundary at all" (`:1173`).
#[tokio::test]
async fn needs_an_open_turn_and_no_open_compaction() {
    let setup = service(json!({}), Some(1_000));
    let closed = conversation(&setup, 1, None, None);
    push(
        &closed,
        "turn/end",
        json!({ "turn": 2, "reason": { "kind": "completed" } }),
        false,
    );
    let nodes = closed.surface_nodes();
    assert_eq!(
        region(&setup, &closed, nodes[0], nodes[1]).await,
        Err(
            "compactRegion: no open turn — automatic compaction events must be enclosed in a turn"
                .into()
        )
    );

    let locked = conversation(&setup, 1, None, None);
    push(
        &locked,
        "compaction/start",
        json!({ "compactionId": "locked-compaction", "turn": 2 }),
        false,
    );
    let nodes = locked.surface_nodes();
    assert_eq!(
        region(&setup, &locked, nodes[0], nodes[1]).await,
        Err("compaction: compaction already in progress; the session compaction lock is already active".into())
    );

    let turnless = setup.sessions.create(SessionId::new("turnless")).unwrap();
    let node = push(&turnless, "user/message", user_message("orphan"), true);
    assert_eq!(
        region(&setup, &turnless, node, node).await,
        Err(
            "compactRegion: no open turn — automatic compaction events must be enclosed in a turn"
                .into()
        )
    );
}

/// dsh: "ignores an unmatched bracket inherited before a later end-seed
/// marker" and "reports a live unmatched bracket as busy"
/// (`manual-compaction.spec.ts:448-478`), through a region.
#[tokio::test]
async fn an_open_bracket_before_a_later_end_seed_is_an_earlier_lifes() {
    let setup = service(json!({}), Some(1_000));
    let session = conversation(&setup, 2, None, None);
    push(
        &session,
        "compaction/start",
        json!({ "compactionId": "inherited", "turn": 3 }),
        false,
    );
    push(&session, "session/end-seed", json!({}), false);
    let nodes = session.surface_nodes();
    assert!(region(&setup, &session, nodes[0], nodes[1]).await.is_ok());
    // Now the lock is this life's own, and closed.
    assert_eq!(events_of(&session, "compaction/end").len(), 1);
}

/// dsh: "records summarizer failures without mutating the surface"
/// (`:1208`).
#[tokio::test]
async fn a_failed_summary_is_recorded_and_changes_nothing() {
    let setup = service(json!({}), Some(1_000));
    setup.fake.fail("summary unavailable");
    let session = conversation(&setup, 2, None, None);
    let before = session.surface_nodes();
    assert_eq!(
        region(&setup, &session, before[0], before[2]).await,
        Err("summary unavailable".into())
    );
    assert_eq!(session.surface_nodes(), before);
    assert_eq!(
        events_of(&session, "compaction/end").pop().unwrap()["error"],
        "summary unavailable"
    );
}

/// A summary-error listener that recovers gets the failure and the span,
/// and the summary is tried again. (dsh: `recover`, `region.ts:400-410`.)
#[tokio::test]
async fn a_listener_that_recovers_has_the_summary_tried_again() {
    struct Once(Mutex<Vec<(String, Vec<Seq>)>>);
    impl SummaryErrorListener for Once {
        fn recover(&self, failure: &SummaryError<'_>, next: SummaryErrorNext<'_>) -> bool {
            let mut heard = self.0.lock().unwrap();
            heard.push((
                failure.error.to_string(),
                failure.source_event_seqs.to_vec(),
            ));
            heard.len() == 1 || next.run()
        }
    }
    let setup = service(json!({}), Some(1_000));
    let listener = Arc::new(Once(Mutex::new(Vec::new())));
    let _registration = setup
        .hooks
        .listen(Arc::clone(&listener) as Arc<dyn SummaryErrorListener>);
    setup.fake.fail("image too large");
    let session = conversation(&setup, 2, None, None);
    let nodes = session.surface_nodes();
    let result = region(&setup, &session, nodes[0], nodes[2]).await.unwrap();
    assert_eq!(setup.fake.calls().len(), 2);
    assert_eq!(
        *listener.0.lock().unwrap(),
        [("image too large".to_owned(), result.shadowed_seqs.clone())]
    );

    // Once the listener stops recovering, the failure stands.
    setup.fake.fail("again");
    let session = conversation(&setup, 2, None, None);
    let nodes = session.surface_nodes();
    assert_eq!(
        region(&setup, &session, nodes[0], nodes[2]).await,
        Err("again".into())
    );
    assert_eq!(listener.0.lock().unwrap().len(), 2);
}

/// dsh: "tolerates concurrent log-only appends while the selected surface
/// is stable" (`:1238`) and "rejects concurrent surface appends before
/// committing the replacement" (`:1257`).
#[tokio::test]
async fn only_a_change_to_the_surface_spoils_a_summary() {
    let setup = service(json!({}), Some(1_000));
    let session = conversation(&setup, 2, None, None);
    let target = session.clone();
    *setup.fake.mutate.lock().unwrap() = Some(Box::new(move || {
        push(
            &target,
            "request/header",
            header(
                json!({ "config": { "provider": MODEL, "model": MODEL } }),
                "change",
            ),
            false,
        );
    }));
    let nodes = session.surface_nodes();
    let result = region(&setup, &session, nodes[0], nodes[2]).await.unwrap();
    assert_eq!(result.shadowed_seqs, nodes[..3]);
    assert_eq!(events_of(&session, "compaction/summary").len(), 1);

    let session = conversation(&setup, 2, None, None);
    let target = session.clone();
    *setup.fake.mutate.lock().unwrap() = Some(Box::new(move || {
        push(
            &target,
            "user/message",
            user_message("concurrent surface mutation"),
            true,
        );
    }));
    let nodes = session.surface_nodes();
    assert_eq!(
        region(&setup, &session, nodes[0], nodes[2]).await,
        Err("compaction: session surface changed during summarization".into())
    );
    assert!(events_of(&session, "compaction/summary").is_empty());
}

/// dsh: "rejects a non-shrinking framed summary under the conversation
/// meter" (`:1276`).
#[tokio::test]
async fn a_summary_no_smaller_than_its_span_is_refused() {
    let setup = service(json!({}), Some(1_000));
    *setup.fake.summary.lock().unwrap() = (0..100)
        .map(|index| ContentBlock::text(format!("verbose {index}")))
        .collect();
    let session = conversation(&setup, 2, None, None);
    let nodes = session.surface_nodes();
    let error = region(&setup, &session, nodes[0], nodes[2])
        .await
        .unwrap_err();
    assert!(
        error.starts_with("summary is not smaller than the shadowed content ("),
        "{error}"
    );
    assert!(events_of(&session, "compaction/summary").is_empty());
}

/// dsh: "lets a model-independent custom summarizer compact without a
/// conversation model" (`:1293`).
#[tokio::test]
async fn a_summarizer_of_ones_own_needs_no_conversation_model() {
    let setup = service(json!({}), Some(1_000));
    let session = setup
        .sessions
        .create(SessionId::new("model-less-region"))
        .unwrap();
    push(&session, "turn/start", json!({ "turn": 1 }), false);
    push(
        &session,
        "user/message",
        user_message(&"history ".repeat(100)),
        true,
    );
    push(
        &session,
        "step/start",
        json!({ "turn": 1, "step": 1 }),
        false,
    );
    push(
        &session,
        "assistant/message",
        assistant(
            1,
            json!([{ "type": "text", "text": "answer ".repeat(100) }]),
        ),
        true,
    );
    push(&session, "step/end", json!({ "turn": 1, "step": 1 }), false);
    let nodes = session.surface_nodes();
    let result = setup
        .engine
        .compact_region(nodes[0], nodes[1], &agent(&session, None), None)
        .await
        .unwrap();
    assert_eq!(result.shadowed_seqs, nodes);
}

// --- the default summarizer ---

/// A setup whose summaries are model calls to `route`.
fn summarizing(config: Value, route: &str) -> (Setup, Arc<Windowed>) {
    let models = Arc::new(ModelRegistry::new());
    let model = Windowed::new(Some(1_000));
    models
        .register(route, Arc::clone(&model) as Arc<dyn Model>)
        .unwrap();
    (with_models(config, models, false), model)
}

/// dsh: "preserves the routed prefix through region summarization with
/// system %j" (`:1387`).
#[tokio::test]
async fn the_call_replays_the_prefix_and_ends_with_the_instruction() {
    for system in [None, Some(""), Some("SYSTEM HEAD\n精确前缀\n")] {
        let (setup, model) = summarizing(json!({}), MODEL);
        let session = conversation(&setup, 3, None, system);
        let tools =
            json!([{ "name": "do_thing", "description": "d", "parameters": { "type": "object" } }]);
        push(
            &session,
            "request/header",
            header(
                json!({ "config": { "provider": MODEL, "model": MODEL }, "tools": tools }),
                "resume",
            ),
            false,
        );
        let nodes = session.surface_nodes();
        let start = usize::from(system.is_some());
        let prefix = session.history_of(&nodes[..start + 2]);
        let result = region(&setup, &session, nodes[start], nodes[start + 1])
            .await
            .unwrap();

        let request = &model.requests()[0];
        assert_eq!(request.system, prefix.system, "{system:?}");
        assert_eq!(
            request.messages[..request.messages.len() - 1],
            prefix.messages
        );
        assert_eq!(
            request.messages.last(),
            Some(&Message::user(COMPACTION_INSTRUCTION))
        );
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "do_thing");
        assert_eq!(request.tools[0].parameters, r#"{"type":"object"}"#);
        assert_eq!(result.shadowed_seqs, nodes[start..start + 2]);
        if system.is_some() {
            assert_eq!(session.surface_nodes()[0], nodes[0]);
        }
        // One model call, its whole output kept.
        let summary = events_of(&session, "compaction/summary").pop().unwrap();
        assert_eq!(summary["llmStreamCall"], true);
        assert_eq!(
            summary["rawOutput"],
            json!([{ "type": "text", "text": "summary" }])
        );
        assert_eq!(summary["provider"], MODEL);
        // dsh's default cap: the headroom, 65,536.
        assert_eq!(summary["maxTokens"], 65_536);
    }
}

/// dsh: "uses configured model/default cap, forwards cancellation, and
/// keeps only safe text" (`:1422`).
#[tokio::test]
async fn the_configured_target_and_cap_are_used_and_only_text_kept() {
    let (setup, model) = summarizing(
        json!({ "summarizationProvider": MODEL, "summarizationModel": MODEL, "maxTokens": 321 }),
        MODEL,
    );
    let usage = Usage {
        input_tokens: 12,
        output_tokens: 3,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    };
    model.reply(Ok(answer(
        &[
            Block::Reasoning {
                text: "private".into(),
                replay: None,
            },
            Block::Text("public summary".into()),
            Block::ToolCall(ToolCall {
                id: "unexpected".into(),
                name: "x".into(),
                arguments: "{}".into(),
            }),
        ],
        FinishReason::Stop,
        Some(usage),
    )));
    let session = conversation(&setup, 1, None, None);
    let input = SummarizationInput {
        tools: None,
        history: session.history_of(&session.surface_nodes()[..1]),
    };
    let output = summarize_with_model(
        &setup.models,
        Some((MODEL.into(), MODEL.into())),
        321,
        &input,
        &agent(&session, Some(("fallback", "fallback"))),
    )
    .await
    .unwrap();
    assert_eq!(output.summary, [ContentBlock::text("public summary")]);
    let SummaryCall::Model { raw_output } = &output.call else {
        panic!("a model call");
    };
    assert_eq!(
        serde_json::to_value(raw_output).unwrap(),
        json!([{ "type": "reasoning", "text": "private" },
               { "type": "text", "text": "public summary" },
               { "type": "tool-call", "id": "unexpected", "name": "x", "arguments": "{}" }])
    );
    assert_eq!(
        (output.provider.as_str(), output.model.as_str()),
        (MODEL, MODEL)
    );
    assert_eq!(output.max_tokens, Some(321));
    assert_eq!(output.usage, Some(TokenUsage::from(usage)));
    let request = &model.requests()[0];
    assert_eq!(request.model, MODEL);
    assert_eq!(request.max_tokens, Some(321));
    let Some(Block::Text(instruction)) = request.messages.last().map(|message| &message.content[0])
    else {
        panic!("the instruction is text");
    };
    assert!(instruction.contains("## Primary Request and Intent"));
    assert!(instruction.contains("Write concise English engineering prose."));
}

/// dsh: "applies the routed model policy without changing the replayed
/// prefix" (`:1499`).
#[tokio::test]
async fn the_routed_models_policy_picks_the_summarizer() {
    let (setup, model) = summarizing(
        json!({ "maxTokens": 111, "modelPolicies": [{ "provider": MODEL, "model": MODEL,
                "summarizationProvider": "policy-summary", "summarizationModel": "policy-summary",
                "maxTokens": 222 }] }),
        MODEL,
    );
    let policy_model = Windowed::new(Some(1_000));
    policy_model.reply(Ok(answer(
        &[Block::Text("policy summary".into())],
        FinishReason::Stop,
        None,
    )));
    setup
        .models
        .register(
            "policy-summary",
            Arc::clone(&policy_model) as Arc<dyn Model>,
        )
        .unwrap();
    let session = conversation(&setup, 3, Some(&"large history ".repeat(100)), None);
    let nodes = session.surface_nodes();
    region(&setup, &session, nodes[0], nodes[3]).await.unwrap();
    assert!(model.requests().is_empty());
    let request = &policy_model.requests()[0];
    assert_eq!(
        (request.model.as_str(), request.max_tokens),
        ("policy-summary", Some(222))
    );
    let summary = events_of(&session, "compaction/summary").pop().unwrap();
    assert_eq!(summary["provider"], "policy-summary");
    assert_eq!(summary["maxTokens"], 222);
}

/// dsh: "fails clearly when no complete summarization target can be
/// resolved" (`:1579`) and "uses a complete AgentOptions target when no
/// durable route exists" (`:1589`).
#[tokio::test]
async fn the_summary_goes_where_the_agent_routes_or_fails_clearly() {
    let (setup, model) = summarizing(json!({}), MODEL);
    let session = setup
        .sessions
        .create(SessionId::new("headerless-summary"))
        .unwrap();
    let input = SummarizationInput {
        tools: None,
        history: karaka_session::History::default(),
    };
    let output = summarize_with_model(&setup.models, None, 10, &input, &routed(&session))
        .await
        .unwrap();
    assert_eq!(
        (output.provider.as_str(), output.model.as_str()),
        (MODEL, MODEL)
    );
    assert_eq!(model.requests()[0].model, MODEL);
    for target in [None, Some(("", MODEL)), Some((MODEL, ""))] {
        assert_eq!(
            summarize_with_model(&setup.models, None, 10, &input, &agent(&session, target))
                .await
                .unwrap_err()
                .message,
            "no provider/model available for summarization: set both BasicCompactionConfig summarization fields, route one request, or set both AgentOptions fields"
        );
    }
}

/// dsh: "rejects terminal finish %#" (`:1608`) and "rejects empty or
/// reasoning-only successful output" (`:1635`).
#[tokio::test]
async fn a_failed_cut_off_or_textless_answer_is_refused() {
    let (setup, model) = summarizing(json!({}), MODEL);
    let session = setup.sessions.create(SessionId::new("finishes")).unwrap();
    let input = SummarizationInput {
        tools: None,
        history: karaka_session::History::default(),
    };
    let owner = routed(&session);
    let ask = || summarize_with_model(&setup.models, None, 10, &input, &owner);
    model.reply(Err(ModelError::new(
        ErrorKind::Unavailable,
        "provider failed",
    )));
    assert_eq!(
        ask().await.unwrap_err(),
        SummarizeError::coded("provider failed", "SERVER")
    );
    model.reply(Ok(answer(
        &[Block::Text("partial".into())],
        FinishReason::MaxTokens,
        None,
    )));
    assert_eq!(
        ask().await.unwrap_err(),
        SummarizeError::coded(
            "summarization truncated at the token cap (incomplete checkpoint)",
            "MAX_TOKENS"
        )
    );
    model.reply(Ok(answer(
        &[Block::Reasoning {
            text: "private".into(),
            replay: None,
        }],
        FinishReason::Stop,
        None,
    )));
    assert_eq!(
        ask().await.unwrap_err().message,
        "summarization produced no text summary content"
    );
}

/// A cancel ends the wait for a summary, and the bracket closes with the
/// abort. (dsh: the signal forwarded to the summarizer, `:1422`.)
#[tokio::test]
async fn a_cancel_ends_the_summary_and_closes_the_bracket() {
    struct Hangs;
    impl Summarizer for Hangs {
        fn summarize<'a>(
            &'a self,
            _: &'a SummarizationInput,
            _: &'a Arc<dyn Agent>,
            _: &'a Session,
            _: Option<&'a karaka_agent::Cancellation>,
        ) -> SummaryFuture<'a> {
            Box::pin(std::future::pending())
        }
    }
    let setup = service(json!({}), Some(1_000));
    let engine = BasicCompactionEngine::new(
        resolve_config(&json!({ "headroomTokens": 0, "maxTokens": 8192 })).unwrap(),
        Arc::clone(&setup.sessions),
        Arc::clone(&setup.meter),
        Arc::clone(&setup.models),
        Arc::clone(&setup.hooks),
    )
    .with_summarizer(Arc::new(Hangs));
    let session = conversation(&setup, 2, None, None);
    let nodes = session.surface_nodes();
    let (switch, cancel) = cancellation();
    let owner = routed(&session);
    let compaction = engine.compact_region(nodes[0], nodes[2], &owner, Some(&cancel));
    let cancelling = async {
        tokio::task::yield_now().await;
        switch.cancel(CancelCause::User);
    };
    let (result, ()) = tokio::join!(compaction, cancelling);
    assert_eq!(result.unwrap_err().to_string(), "summarization aborted");
    assert_eq!(
        events_of(&session, "compaction/end").pop().unwrap()["error"],
        "summarization aborted"
    );
    assert_eq!(session.surface_nodes(), nodes);
}

// --- optional model-free tool-result pruning ---

/// dsh: "does not prune a below-pressure session opportunistically"
/// (`:948`).
#[tokio::test]
async fn a_session_below_pressure_isnt_pruned() {
    let setup = with_pruner(service(
        json!({ "auto": false, "thresholdRatio": 0.8, "retainTokens": 100 }),
        Some(10_000),
    ));
    let session = oversized_tool_result_in(&setup.sessions, 3_000, false);
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Ok(None)
    );
    assert!(setup.fake.calls().is_empty());
    assert_eq!(session.surface_generation(), 0);
}

/// dsh: "skips LLM summarization when pruning alone clears pressure"
/// (`:967`).
#[tokio::test]
async fn pruning_alone_can_clear_the_pressure() {
    let setup = with_pruner(service(
        json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 50 }),
        Some(1_000),
    ));
    let session = oversized_tool_result_in(&setup.sessions, 3_000, false);
    assert!(setup.meter.measure(&session, None).unwrap().total_tokens >= 500);
    assert_eq!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure).await,
        Ok(None)
    );
    assert!(setup.meter.measure(&session, None).unwrap().total_tokens < 500);
    assert!(setup.fake.calls().is_empty());
    assert_eq!(session.surface_generation(), 1);
}

/// dsh: "summarizes the pruned surface when pruning is insufficient"
/// (`:986`).
#[tokio::test]
async fn the_pruned_surface_is_summarized_when_pruning_isnt_enough() {
    let setup = with_pruner(service(
        json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 50 }),
        Some(2_000),
    ));
    let session = tool_conversation(&setup);
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
    let calls = setup.fake.calls();
    assert_eq!(calls.len(), 1);
    let replayed = summarized_text(&calls[0].0);
    assert!(replayed.contains("tool result middle pruned"), "{replayed}");
    assert!(!replayed.contains(&"result 1 ".repeat(300)));
}

/// dsh: "retains the original compaction-basic behavior without the
/// optional plugin" (`:1004`).
#[tokio::test]
async fn without_a_pruner_results_stay_whole() {
    let setup = service(
        json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 50 }),
        Some(2_000),
    );
    let session = oversized_tool_result_in(&setup.sessions, 3_000, true);
    assert!(
        compact_if_needed(&setup, &session, CompactionTrigger::Pressure)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(setup.fake.calls().len(), 1);
    let results: Vec<Value> = session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == "tool/result")
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0]["data"]["message"]["content"][0],
        json!({ "type": "text", "text": "X".repeat(3_000) })
    );
}
