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

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_core::Stream;
use karaka_agent::{
    Agent, FrameListener, FrameListeners, FrameSubscription, InboxError, ModelSelection, WhenIdle,
    cancellation,
};
use karaka_compaction::{
    CompactionEngine, CompactionEvent, CompactionTrigger, SummaryError, SummaryErrorHooks,
    SummaryErrorListener, SummaryErrorNext, is_compact_checkpoint_source,
};
use karaka_compaction_basic::{
    BasicCompactionEngine, COMPACTION_INSTRUCTION, SUMMARY_CLOSE_TAG, SUMMARY_OPEN_TAG,
    SummarizationInput, SummarizeError, Summarizer, SummaryCall, SummaryFuture, SummaryResult,
    resolve_config, select_compactable_range, summarize_with_model,
};
use karaka_model::{
    Block, BlockType, ErrorKind, Event, EventStream, FinishReason, Message, Model, ModelError,
    ModelInfo, ModelInfoError, ModelRegistry, Request, ToolCall, Usage,
};
use karaka_session::{
    CancelCause, ContentBlock, Entry, Seq, Session, SessionEvent, SessionId, SessionStore,
    TokenUsage, UserMessage,
};
use karaka_token_meter::TokenMeter;
use serde_json::{Value, json};

const MODEL: &str = "test-model";

// --- the agent ---

struct Stub {
    id: SessionId,
    target: Mutex<Option<ModelSelection>>,
    frames: FrameListeners,
}

impl Agent for Stub {
    fn id(&self) -> &SessionId {
        &self.id
    }
    fn followup(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn steer(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn inject(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn cancel(&self, _: CancelCause) {}
    fn when_idle(&self) -> WhenIdle<'_> {
        Box::pin(async {})
    }
    fn subscribe(&self, listener: FrameListener) -> FrameSubscription {
        self.frames.subscribe(listener)
    }
    fn request_target(&self) -> Option<ModelSelection> {
        self.target.lock().unwrap().clone()
    }
}

/// The agent of `session`, routing to `route` with `model`, or nowhere.
fn agent(session: &Session, target: Option<(&str, &str)>) -> Arc<dyn Agent> {
    Arc::new(Stub {
        id: session.id().clone(),
        target: Mutex::new(target.map(|(provider, model)| ModelSelection {
            provider: provider.into(),
            model: model.into(),
            reasoning_effort: None,
        })),
        frames: FrameListeners::new(),
    })
}

fn routed(session: &Session) -> Arc<dyn Agent> {
    agent(session, Some((MODEL, MODEL)))
}

// --- the model ---

/// A route's model: it states a window and a default limit, and answers
/// each call with the next scripted reply, keeping every request.
struct Windowed {
    window: Option<u64>,
    default_max_tokens: Option<u32>,
    replies: Mutex<VecDeque<Result<Vec<Event>, ModelError>>>,
    requests: Mutex<Vec<Request>>,
}

impl Windowed {
    fn new(window: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            window,
            default_max_tokens: None,
            replies: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn reply(&self, reply: Result<Vec<Event>, ModelError>) {
        self.replies.lock().unwrap().push_back(reply);
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Model for Windowed {
    fn provider(&self) -> &str {
        "mock"
    }

    fn model_info(&self, _: &str) -> Result<ModelInfo, ModelInfoError> {
        Ok(ModelInfo {
            context_window: self.window,
            default_max_tokens: self.default_max_tokens,
        })
    }

    fn stream(&self, request: Request) -> EventStream {
        self.requests.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok(answer(
                &[Block::Text("summary".into())],
                FinishReason::Stop,
                None,
            ))
        });
        let items: VecDeque<Result<Event, ModelError>> = match reply {
            Ok(events) => events.into_iter().map(Ok).collect(),
            Err(error) => VecDeque::from([Err(error)]),
        };
        Box::pin(Played(items))
    }
}

struct Played(VecDeque<Result<Event, ModelError>>);

impl Stream for Played {
    type Item = Result<Event, ModelError>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(self.0.pop_front())
    }
}

/// A stream with `blocks`, then usage, then `finish`.
fn answer(blocks: &[Block], finish: FinishReason, usage: Option<Usage>) -> Vec<Event> {
    let mut events = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let block_type = match block {
            Block::Text(_) => BlockType::Text,
            Block::Reasoning { .. } => BlockType::Reasoning,
            _ => BlockType::ToolCall,
        };
        events.push(Event::BlockStart { index, block_type });
        events.push(Event::BlockEnd {
            index,
            block: block.clone(),
        });
    }
    events.push(Event::Usage {
        usage: usage.unwrap_or(Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        }),
    });
    events.push(Event::Finish { reason: finish });
    events
}

// --- the summarizer ---

type Mutation = Box<dyn Fn() + Send + Sync>;

/// dsh's `TestCompactionEngine`'s `summarize`: a fixed summary, or a
/// failure, and every input it was given.
struct Fake {
    summary: Mutex<Vec<ContentBlock>>,
    raw_output: Mutex<Option<Vec<ContentBlock>>>,
    usage: Mutex<Option<TokenUsage>>,
    errors: Mutex<VecDeque<SummarizeError>>,
    mutate: Mutex<Option<Mutation>>,
    calls: Mutex<Vec<(SummarizationInput, bool)>>,
}

impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            summary: Mutex::new(vec![ContentBlock::text("small checkpoint")]),
            raw_output: Mutex::new(None),
            usage: Mutex::new(None),
            errors: Mutex::new(VecDeque::new()),
            mutate: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<(SummarizationInput, bool)> {
        self.calls.lock().unwrap().clone()
    }

    fn fail(&self, message: &str) {
        self.errors
            .lock()
            .unwrap()
            .push_back(SummarizeError::new(message));
    }
}

impl Summarizer for Fake {
    fn summarize<'a>(
        &'a self,
        input: &'a SummarizationInput,
        _: &'a Arc<dyn Agent>,
        _: &'a Session,
        cancel: Option<&'a karaka_agent::Cancellation>,
    ) -> SummaryFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((input.clone(), cancel.is_some()));
            if let Some(mutate) = self.mutate.lock().unwrap().as_ref() {
                mutate();
            }
            if let Some(error) = self.errors.lock().unwrap().pop_front() {
                return Err(error);
            }
            Ok(SummaryResult {
                summary: self.summary.lock().unwrap().clone(),
                call: SummaryCall::Other {
                    raw_output: self.raw_output.lock().unwrap().clone(),
                },
                provider: "summary-provider".into(),
                model: "summary-model".into(),
                max_tokens: Some(123),
                usage: self.usage.lock().unwrap().clone(),
            })
        })
    }
}

// --- the setup ---

struct Setup {
    sessions: Arc<SessionStore>,
    meter: Arc<TokenMeter>,
    models: Arc<ModelRegistry>,
    hooks: Arc<SummaryErrorHooks>,
    fake: Arc<Fake>,
    engine: BasicCompactionEngine,
}

/// dsh's `service()`: `headroomTokens: 0, maxTokens: 8192` under `config`,
/// with [`MODEL`] routed to a model whose window is `window`.
fn service(config: Value, window: Option<u64>) -> Setup {
    let mut merged = json!({ "headroomTokens": 0, "maxTokens": 8192 });
    for (key, value) in config.as_object().unwrap() {
        merged[key] = value.clone();
    }
    let models = Arc::new(ModelRegistry::new());
    models.register(MODEL, Windowed::new(window)).unwrap();
    with_models(merged, models, true)
}

fn with_models(config: Value, models: Arc<ModelRegistry>, fake_summarizer: bool) -> Setup {
    let sessions = Arc::new(SessionStore::new());
    let meter = Arc::new(TokenMeter::new());
    let hooks = Arc::new(SummaryErrorHooks::new());
    let fake = Fake::new();
    let mut engine = BasicCompactionEngine::new(
        resolve_config(&config).unwrap(),
        Arc::clone(&sessions),
        Arc::clone(&meter),
        Arc::clone(&models),
        Arc::clone(&hooks),
    );
    if fake_summarizer {
        engine = engine.with_summarizer(Arc::clone(&fake) as Arc<dyn Summarizer>);
    }
    Setup {
        sessions,
        meter,
        models,
        hooks,
        fake,
        engine,
    }
}

fn pressure_config() -> Value {
    json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 180 })
}

// --- sessions ---

/// Appends `event`, given its type and data, at the session's end.
fn push(session: &Session, kind: &str, data: Value, surface: bool) -> Seq {
    let mut event =
        json!({ "type": kind, "seq": session.len(), "time": session.len() + 1, "data": data });
    if surface {
        event["surfaceOp"] = json!("append");
    }
    let entry: Entry = serde_json::from_value(event).unwrap();
    session.append(entry.event).unwrap()
}

fn user_message(text: &str) -> Value {
    json!({ "id": format!("u-{}", text.len()), "role": "user",
            "content": [{ "type": "text", "text": text }], "source": { "kind": "user" } })
}

fn assistant(turn: u64, content: Value) -> Value {
    json!({ "turn": turn, "step": 1, "stream": [], "message": { "id": format!("a-{turn}"),
            "role": "assistant", "content": content,
            "source": { "kind": "model", "provider": MODEL, "model": MODEL } } })
}

fn header(config: Value, reason: &str) -> Value {
    json!({ "header": config, "reason": reason })
}

/// dsh's `conversation()`: closed two-message turns, a header on the
/// first, then one open turn. `system` puts a system prompt at node 0.
fn conversation(setup: &Setup, turns: u64, text: Option<&str>, system: Option<&str>) -> Session {
    let fixture = vec!["fixture"; 40].join(" ");
    let text = text.unwrap_or(&fixture);
    let session = setup
        .sessions
        .create(SessionId::new(format!(
            "conversation-{turns}-{}",
            setup.sessions.list().len()
        )))
        .unwrap();
    for turn in 1..=turns {
        push(&session, "turn/start", json!({ "turn": turn }), false);
        if turn == 1
            && let Some(system) = system
        {
            let content = if system.is_empty() {
                json!([])
            } else {
                json!([{ "type": "text", "text": system }])
            };
            push(
                &session,
                "system/message",
                json!({ "turn": 1, "step": 1, "message": { "id": "system", "role": "system",
                        "content": content, "source": { "kind": "system-prompt" } } }),
                true,
            );
        }
        push(
            &session,
            "user/message",
            user_message(&format!("{text} user {turn}")),
            true,
        );
        push(
            &session,
            "step/start",
            json!({ "turn": turn, "step": 1 }),
            false,
        );
        if turn == 1 {
            push(
                &session,
                "request/header",
                header(
                    json!({ "config": { "provider": MODEL, "model": MODEL } }),
                    "initial",
                ),
                false,
            );
        }
        push(
            &session,
            "assistant/message",
            assistant(
                turn,
                json!([{ "type": "text", "text": format!("{text} assistant {turn}") }]),
            ),
            true,
        );
        push(
            &session,
            "step/end",
            json!({ "turn": turn, "step": 1 }),
            false,
        );
        push(
            &session,
            "turn/end",
            json!({ "turn": turn, "reason": { "kind": "completed" } }),
            false,
        );
    }
    push(&session, "turn/start", json!({ "turn": turns + 1 }), false);
    session
}

/// A tool call and its result, in turn `turn`.
fn tool_step(session: &Session, turn: u64, call: &str, result: &str, prefix: Option<&str>) {
    let mut content = vec![];
    if let Some(prefix) = prefix {
        content.push(json!({ "type": "text", "text": prefix }));
    }
    content.push(json!({ "type": "tool-call", "id": call, "name": "read", "arguments": "{}" }));
    push(
        &session.clone(),
        "assistant/message",
        assistant(turn, Value::Array(content)),
        true,
    );
    push(
        session,
        "tool/call",
        json!({ "turn": turn, "step": 1, "callId": call, "name": "read", "arguments": "{}" }),
        false,
    );
    push(
        session,
        "tool/result",
        json!({ "turn": turn, "step": 1, "message": { "id": format!("r-{call}"), "role": "tool",
                "source": { "kind": "tool", "callId": call }, "toolCallId": call,
                "content": [{ "type": "text", "text": result }] } }),
        true,
    );
}

/// dsh's `toolConversation()`: three turns, each a prompt, a call with
/// text, and its result.
fn tool_conversation(setup: &Setup) -> Session {
    let session = setup.sessions.create(SessionId::new("tools")).unwrap();
    for turn in 1..=3 {
        push(&session, "turn/start", json!({ "turn": turn }), false);
        push(
            &session,
            "user/message",
            user_message(&format!("request {turn} ").repeat(300)),
            true,
        );
        push(
            &session,
            "step/start",
            json!({ "turn": turn, "step": 1 }),
            false,
        );
        if turn == 1 {
            push(
                &session,
                "request/header",
                header(
                    json!({ "config": { "provider": MODEL, "model": MODEL } }),
                    "initial",
                ),
                false,
            );
        }
        tool_step(
            &session,
            turn,
            &format!("call-{turn}"),
            &format!("result {turn} ").repeat(300),
            Some(&format!("calling {turn} ").repeat(300)),
        );
        push(
            &session,
            "step/end",
            json!({ "turn": turn, "step": 1 }),
            false,
        );
        push(
            &session,
            "turn/end",
            json!({ "turn": turn, "reason": { "kind": "completed" } }),
            false,
        );
    }
    push(&session, "turn/start", json!({ "turn": 4 }), false);
    session
}

/// One closed step whose whole surface is a single call and its result.
fn single_tool_pair(setup: &Setup, name: &str, header_logged: bool) -> Session {
    let session = setup.sessions.create(SessionId::new(name)).unwrap();
    push(&session, "turn/start", json!({ "turn": 1 }), false);
    push(
        &session,
        "step/start",
        json!({ "turn": 1, "step": 1 }),
        false,
    );
    if header_logged {
        push(
            &session,
            "request/header",
            header(
                json!({ "config": { "provider": MODEL, "model": MODEL } }),
                "initial",
            ),
            false,
        );
    }
    tool_step(&session, 1, "only", "result", None);
    push(&session, "step/end", json!({ "turn": 1, "step": 1 }), false);
    session
}

fn events_of(session: &Session, kind: &str) -> Vec<Value> {
    session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == kind)
        .map(|entry| serde_json::to_value(entry).unwrap()["data"].clone())
        .collect()
}

async fn compact_if_needed(
    setup: &Setup,
    session: &Session,
    trigger: CompactionTrigger,
) -> Result<Option<karaka_compaction::CompactionResult>, String> {
    let (_switch, cancel) = cancellation();
    setup
        .engine
        .compact_if_needed(&routed(session), trigger, &cancel)
        .await
        .map_err(|error| error.to_string())
}

async fn region(
    setup: &Setup,
    session: &Session,
    start: Seq,
    end: Seq,
) -> Result<karaka_compaction::CompactionResult, String> {
    setup
        .engine
        .compact_region(start, end, &routed(session), None)
        .await
        .map_err(|error| error.to_string())
}

fn texts(history: &karaka_session::History) -> String {
    history
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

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
