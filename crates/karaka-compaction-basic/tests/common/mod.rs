//! Helpers the engine's and the automatic triggers' tests share: a stub
//! agent, a scripted model with a window, a fake summarizer, and dsh's
//! session fixtures.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_core::Stream;
use karaka_agent::{
    Agent, FrameListener, FrameListeners, FrameSubscription, InboxError, ModelSelection, WhenIdle,
    cancellation,
};
use karaka_compaction::{CompactionEngine, CompactionTrigger, SummaryErrorHooks};
use karaka_compaction_basic::{
    BasicCompactionEngine, SummarizationInput, SummarizeError, Summarizer, SummaryCall,
    SummaryFuture, SummaryResult, resolve_config,
};
use karaka_model::{
    Block, BlockType, Event, EventStream, FinishReason, Model, ModelError, ModelInfo,
    ModelInfoError, ModelRegistry, Request, Usage,
};
use karaka_session::{
    CancelCause, ContentBlock, Entry, Seq, Session, SessionId, SessionStore, TokenUsage,
    UserMessage,
};
use karaka_token_meter::TokenMeter;
use serde_json::{Value, json};

pub const MODEL: &str = "test-model";

// --- the agent ---

pub struct Stub {
    pub id: SessionId,
    pub target: Mutex<Option<ModelSelection>>,
    pub frames: FrameListeners,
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
    /// Never idle: a test that needs the agent to go idle uses its own.
    fn when_idle(&self) -> WhenIdle<'_> {
        Box::pin(std::future::pending())
    }
    fn subscribe(&self, listener: FrameListener) -> FrameSubscription {
        self.frames.subscribe(listener)
    }
    fn request_target(&self) -> Option<ModelSelection> {
        self.target.lock().unwrap().clone()
    }
}

/// The agent of `session`, routing to `route` with `model`, or nowhere.
pub fn agent(session: &Session, target: Option<(&str, &str)>) -> Arc<dyn Agent> {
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

pub fn routed(session: &Session) -> Arc<dyn Agent> {
    agent(session, Some((MODEL, MODEL)))
}

// --- the model ---

/// A route's model: it states a window and a default limit, and answers
/// each call with the next scripted reply, keeping every request.
pub struct Windowed {
    pub window: Option<u64>,
    pub default_max_tokens: Option<u32>,
    pub replies: Mutex<VecDeque<Result<Vec<Event>, ModelError>>>,
    pub requests: Mutex<Vec<Request>>,
}

impl Windowed {
    pub fn new(window: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            window,
            default_max_tokens: None,
            replies: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub fn reply(&self, reply: Result<Vec<Event>, ModelError>) {
        self.replies.lock().unwrap().push_back(reply);
    }

    pub fn requests(&self) -> Vec<Request> {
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
            reads_images: false,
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

pub struct Played(VecDeque<Result<Event, ModelError>>);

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
pub fn answer(blocks: &[Block], finish: FinishReason, usage: Option<Usage>) -> Vec<Event> {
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

pub type Mutation = Box<dyn Fn() + Send + Sync>;

/// dsh's `TestCompactionEngine`'s `summarize`: a fixed summary, or a
/// failure, and every input it was given.
pub struct Fake {
    pub summary: Mutex<Vec<ContentBlock>>,
    pub raw_output: Mutex<Option<Vec<ContentBlock>>>,
    pub usage: Mutex<Option<TokenUsage>>,
    pub errors: Mutex<VecDeque<SummarizeError>>,
    pub mutate: Mutex<Option<Mutation>>,
    pub calls: Mutex<Vec<(SummarizationInput, bool)>>,
}

impl Fake {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            summary: Mutex::new(vec![ContentBlock::text("small checkpoint")]),
            raw_output: Mutex::new(None),
            usage: Mutex::new(None),
            errors: Mutex::new(VecDeque::new()),
            mutate: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub fn calls(&self) -> Vec<(SummarizationInput, bool)> {
        self.calls.lock().unwrap().clone()
    }

    pub fn fail(&self, message: &str) {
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

pub struct Setup {
    pub sessions: Arc<SessionStore>,
    pub meter: Arc<TokenMeter>,
    pub models: Arc<ModelRegistry>,
    pub hooks: Arc<SummaryErrorHooks>,
    pub fake: Arc<Fake>,
    pub engine: BasicCompactionEngine,
}

/// dsh's `service()`: `headroomTokens: 0, maxTokens: 8192` under `config`,
/// with [`MODEL`] routed to a model whose window is `window`.
pub fn service(config: Value, window: Option<u64>) -> Setup {
    let mut merged = json!({ "headroomTokens": 0, "maxTokens": 8192 });
    for (key, value) in config.as_object().unwrap() {
        merged[key] = value.clone();
    }
    let models = Arc::new(ModelRegistry::new());
    models.register(MODEL, Windowed::new(window)).unwrap();
    with_models(merged, models, true)
}

pub fn with_models(config: Value, models: Arc<ModelRegistry>, fake_summarizer: bool) -> Setup {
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

pub fn pressure_config() -> Value {
    json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 180 })
}

// --- sessions ---

/// Appends `event`, given its type and data, at the session's end.
pub fn push(session: &Session, kind: &str, data: Value, surface: bool) -> Seq {
    let mut event =
        json!({ "type": kind, "seq": session.len(), "time": session.len() + 1, "data": data });
    if surface {
        event["surfaceOp"] = json!("append");
    }
    let entry: Entry = serde_json::from_value(event).unwrap();
    session.append(entry.event).unwrap()
}

pub fn user_message(text: &str) -> Value {
    json!({ "id": format!("u-{}", text.len()), "role": "user",
            "content": [{ "type": "text", "text": text }], "source": { "kind": "user" } })
}

pub fn assistant(turn: u64, content: Value) -> Value {
    json!({ "turn": turn, "step": 1, "stream": [], "message": { "id": format!("a-{turn}"),
            "role": "assistant", "content": content,
            "source": { "kind": "model", "provider": MODEL, "model": MODEL } } })
}

pub fn header(config: Value, reason: &str) -> Value {
    json!({ "header": config, "reason": reason })
}

/// dsh's `conversation()`: closed two-message turns, a header on the
/// first, then one open turn. `system` puts a system prompt at node 0.
pub fn conversation(
    setup: &Setup,
    turns: u64,
    text: Option<&str>,
    system: Option<&str>,
) -> Session {
    conversation_in(&setup.sessions, turns, text, system)
}

/// [`conversation`] in `sessions`.
pub fn conversation_in(
    sessions: &SessionStore,
    turns: u64,
    text: Option<&str>,
    system: Option<&str>,
) -> Session {
    let fixture = vec!["fixture"; 40].join(" ");
    let text = text.unwrap_or(&fixture);
    let session = sessions
        .create(SessionId::new(format!(
            "conversation-{turns}-{}",
            sessions.list().len()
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
pub fn tool_step(session: &Session, turn: u64, call: &str, result: &str, prefix: Option<&str>) {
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
pub fn tool_conversation(setup: &Setup) -> Session {
    tool_conversation_in(&setup.sessions)
}

/// [`tool_conversation`] in `sessions`.
pub fn tool_conversation_in(sessions: &SessionStore) -> Session {
    let session = sessions.create(SessionId::new("tools")).unwrap();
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
pub fn single_tool_pair(setup: &Setup, name: &str, header_logged: bool) -> Session {
    single_tool_pair_in(&setup.sessions, name, header_logged)
}

/// [`single_tool_pair`] in `sessions`.
pub fn single_tool_pair_in(sessions: &SessionStore, name: &str, header_logged: bool) -> Session {
    let session = sessions.create(SessionId::new(name)).unwrap();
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

pub fn events_of(session: &Session, kind: &str) -> Vec<Value> {
    session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == kind)
        .map(|entry| serde_json::to_value(entry).unwrap()["data"].clone())
        .collect()
}

pub async fn compact_if_needed(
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

pub async fn region(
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

pub fn texts(history: &karaka_session::History) -> String {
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

/// dsh's `oversizedToolResult`: one closed routed step whose tool result is
/// `chars` long, after an older prompt with `with_prompt`, then an open
/// turn.
pub fn oversized_tool_result_in(
    sessions: &SessionStore,
    chars: usize,
    with_prompt: bool,
) -> Session {
    let session = sessions
        .create(SessionId::new(format!(
            "oversized-tool-{chars}-{}",
            sessions.list().len()
        )))
        .unwrap();
    push(&session, "turn/start", json!({ "turn": 1 }), false);
    if with_prompt {
        push(
            &session,
            "user/message",
            user_message(&"older history ".repeat(200)),
            true,
        );
    }
    push(
        &session,
        "step/start",
        json!({ "turn": 1, "step": 1 }),
        false,
    );
    push(
        &session,
        "request/header",
        header(
            json!({ "config": { "provider": MODEL, "model": MODEL } }),
            "initial",
        ),
        false,
    );
    push(
        &session,
        "assistant/message",
        assistant(
            1,
            json!([{ "type": "tool-call", "id": "oversized", "name": "bash", "arguments": "{}" }]),
        ),
        true,
    );
    push(
        &session,
        "tool/call",
        json!({ "turn": 1, "step": 1, "callId": "oversized", "name": "bash", "arguments": "{}" }),
        false,
    );
    push(
        &session,
        "tool/result",
        json!({ "turn": 1, "step": 1, "meta": { "presentation": "preserved" },
                "message": { "id": "r-oversized", "role": "tool",
                "source": { "kind": "tool", "callId": "oversized" }, "toolCallId": "oversized",
                "content": [{ "type": "text", "text": "X".repeat(chars) }] } }),
        true,
    );
    push(&session, "step/end", json!({ "turn": 1, "step": 1 }), false);
    push(
        &session,
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
        false,
    );
    push(&session, "turn/start", json!({ "turn": 2 }), false);
    session
}

/// dsh's prune config in compaction-basic's tests.
pub fn prune_config() -> karaka_compaction_tool_result_pruner::ResolvedConfig {
    karaka_compaction_tool_result_pruner::resolve_config(
        &json!({ "thresholdChars": 100, "headChars": 20, "tailChars": 10 }),
    )
    .unwrap()
}

/// `setup` whose engine prunes first, with [`prune_config`].
pub fn with_pruner(setup: Setup) -> Setup {
    let pruner = Arc::new(karaka_compaction_tool_result_pruner::ToolResultPruner::new(
        prune_config(),
        Arc::clone(&setup.meter),
    ));
    Setup {
        engine: setup.engine.with_tool_result_pruner(pruner),
        ..setup
    }
}

/// Every tool result's text on `input`'s history.
pub fn summarized_text(input: &SummarizationInput) -> String {
    input
        .history
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .map(|block| match block {
            Block::Text(text) => text.clone(),
            Block::ToolResult(result) => format!("{:?}", result),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}
