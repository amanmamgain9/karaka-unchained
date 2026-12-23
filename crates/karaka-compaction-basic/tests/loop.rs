//! Compaction through the real loop, from dsh's
//! `compaction-loop-repro.spec.ts` and `runtime-context-admission.spec.ts`.
//!
//! Not ported: "uses the model actually routed by agent/request" (`:208`),
//! since Karaka has no `agent/request` waterfall; and the system-prompt
//! pressure cases (`:297-371`), which are the token meter's and the loop's,
//! with no compaction in them.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_core::Stream;
use karaka_agent::{Agent, Agents};
use karaka_agent_loop::{AgentLoopPlugin, LoopConfig};
use karaka_compaction::{
    CompactionHooksPlugin, tool_pairing_balanced_after, tool_pairing_balanced_before,
};
use karaka_compaction_basic::{
    CompactionBasicPlugin, SummarizationInput, Summarizer, SummaryCall, SummaryFuture,
    SummaryResult, resolve_config,
};
use karaka_compaction_tool_result_pruner::{
    ToolResultPrunerPlugin, resolve_config as resolve_pruner,
};
use karaka_fs_local::LocalFsPlugin;
use karaka_kernel::{DynPlugin, Runtime};
use karaka_model::{
    Block, BlockType, ErrorKind, Event, EventStream, FinishReason, Message, Model, ModelError,
    ModelInfo, ModelInfoError, ModelRegistry, ModelsPlugin, Request, RetryPolicy,
    RetryPolicyConfig, ToolCall, ToolSchema, Usage,
};
use karaka_retry::RetryPlugin;
use karaka_session::{
    ContentBlock, Entry, Session, SessionEvent, SessionId, SessionStore, SessionsPlugin,
    TurnEndReason, UserMessage, UserSource,
};
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_system_prompt::{SystemPromptConfig, SystemPromptPlugin};
use karaka_token_meter::TokenMeterPlugin;
use karaka_tools::{Tool, ToolFuture, ToolOutput, ToolRegistry, ToolRun, ToolsPlugin};
use karaka_working_directory::{WorkingDirectoryConfig, WorkingDirectoryPlugin};
use serde_json::{Value, json};

const ROUTE: &str = "mock";

/// How a script answers: the request, the conversation call's number
/// (from 0), and whether it is a summary call.
type Script = Box<dyn Fn(&Request, usize) -> Result<Vec<Event>, ModelError> + Send + Sync>;

/// A model with a window that answers by script, telling summary calls,
/// whose last message is the compaction instruction, from the
/// conversation's, as dsh's adapters do.
struct Scripted {
    window: u64,
    script: Script,
    summary: String,
    conversation: Mutex<Vec<Request>>,
    summaries: Mutex<Vec<Request>>,
    retry: RetryPolicy,
}

impl Scripted {
    fn new(window: u64, summary: &str, script: Script) -> Arc<Self> {
        Arc::new(Self {
            window,
            script,
            summary: summary.into(),
            conversation: Mutex::default(),
            summaries: Mutex::default(),
            retry: RetryPolicy::default(),
        })
    }
}

fn summarizing(request: &Request) -> bool {
    request.messages.last().is_some_and(|message| {
        message.content.iter().any(
            |block| matches!(block, Block::Text(text) if text.contains("acting as a compaction engine")),
        )
    })
}

impl Model for Scripted {
    fn provider(&self) -> &str {
        "mock"
    }

    fn retry_policy(&self) -> RetryPolicy {
        self.retry.clone()
    }

    fn model_info(&self, _: &str) -> Result<ModelInfo, ModelInfoError> {
        Ok(ModelInfo {
            context_window: Some(self.window),
            default_max_tokens: None,
            reads_images: false,
        })
    }

    fn stream(&self, request: Request) -> EventStream {
        let reply = if summarizing(&request) {
            self.summaries.lock().unwrap().push(request);
            Ok(answer(
                &[Block::Text(self.summary.clone())],
                FinishReason::Stop,
            ))
        } else {
            let mut conversation = self.conversation.lock().unwrap();
            let number = conversation.len();
            conversation.push(request.clone());
            (self.script)(&request, number)
        };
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

fn answer(blocks: &[Block], finish: FinishReason) -> Vec<Event> {
    let mut events = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let block_type = match block {
            Block::Text(_) => BlockType::Text,
            _ => BlockType::ToolCall,
        };
        events.push(Event::BlockStart { index, block_type });
        events.push(Event::BlockEnd {
            index,
            block: block.clone(),
        });
    }
    events.push(Event::Usage {
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    });
    events.push(Event::Finish { reason: finish });
    events
}

/// dsh's `work` tool fixture.
struct Work;

impl Tool for Work {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "work".into(),
            description: "does work".into(),
            parameters: r#"{"type":"object","properties":{"i":{"type":"number"}}}"#.into(),
        }
    }

    fn execute<'a>(&'a self, _: Value, _: ToolRun) -> ToolFuture<'a> {
        Box::pin(async { ToolOutput::ok("work result") })
    }
}

/// dsh's `ReproCompactionEngine`: a fixed summary, no model call.
struct Repro;

impl Summarizer for Repro {
    fn summarize<'a>(
        &'a self,
        _: &'a SummarizationInput,
        _: &'a Arc<dyn Agent>,
        _: &'a Session,
        _: Option<&'a karaka_agent::Cancellation>,
    ) -> SummaryFuture<'a> {
        Box::pin(async {
            Ok(SummaryResult {
                summary: vec![ContentBlock::text("CHECKPOINT SUMMARY")],
                call: SummaryCall::Other { raw_output: None },
                provider: "mock".into(),
                model: "stub".into(),
                max_tokens: None,
                usage: None,
            })
        })
    }
}

struct Looped {
    runtime: Runtime,
    sessions: Arc<SessionStore>,
}

impl Looped {
    async fn run(&self, id: &str, text: &str) -> Session {
        let agent = self
            .runtime
            .get::<dyn Agents>()
            .open(SessionId::new(id))
            .unwrap();
        agent
            .followup(UserMessage::text(
                format!("user-{id}"),
                UserSource::user(),
                text,
            ))
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), agent.when_idle())
            .await
            .expect("the agent goes idle");
        self.sessions.get(&SessionId::new(id)).unwrap()
    }
}

/// The loop at [`ROUTE`], the `work` tool, the meter and compaction with
/// `config`, `model` under the route, and `extra` plugins.
async fn looped(
    config: Value,
    model: Arc<Scripted>,
    summarizer: Option<Arc<dyn Summarizer>>,
    extra: Vec<Box<dyn DynPlugin>>,
    prompt: SystemPromptConfig,
    seed: Option<(&str, Vec<Entry>)>,
) -> Looped {
    looped_pruning(config, model, summarizer, extra, prompt, seed, false).await
}

/// [`looped`], with the tool-result pruner mounted at dsh's test budgets
/// and run first, as the binary composes them, when `pruning`.
async fn looped_pruning(
    config: Value,
    model: Arc<Scripted>,
    summarizer: Option<Arc<dyn Summarizer>>,
    mut extra: Vec<Box<dyn DynPlugin>>,
    prompt: SystemPromptConfig,
    seed: Option<(&str, Vec<Entry>)>,
    pruning: bool,
) -> Looped {
    let mut compaction = CompactionBasicPlugin::new(resolve_config(&config).unwrap());
    if pruning {
        compaction = compaction.with_tool_result_pruner();
        extra.push(Box::new(ToolResultPrunerPlugin::new(
            resolve_pruner(&json!({ "thresholdChars": 100, "headChars": 20, "tailChars": 10 }))
                .unwrap(),
        )));
    }
    if let Some(summarizer) = summarizer {
        compaction = compaction.with_summarizer(summarizer);
    }
    let mut plugins: Vec<Box<dyn DynPlugin>> = vec![
        Box::new(AgentLoopPlugin::new(LoopConfig::new(ROUTE, "mock"))),
        Box::new(SystemPromptPlugin::new(prompt)),
        Box::new(SessionsPlugin),
        Box::new(SessionProjectionsPlugin),
        Box::new(ToolsPlugin),
        Box::new(ModelsPlugin),
        Box::new(TokenMeterPlugin),
        Box::new(CompactionHooksPlugin),
        Box::new(compaction),
    ];
    plugins.extend(extra);
    let runtime = Runtime::start(plugins).await.expect("the runtime starts");
    runtime
        .get::<ModelRegistry>()
        .register(ROUTE, model as Arc<dyn Model>)
        .unwrap();
    runtime
        .get::<ToolRegistry>()
        .register(Arc::new(Work))
        .unwrap();
    let sessions = runtime.get::<SessionStore>();
    if let Some((id, entries)) = seed {
        sessions.restore(SessionId::new(id), entries).unwrap();
    }
    Looped { runtime, sessions }
}

fn quiet() -> SystemPromptConfig {
    SystemPromptConfig {
        include_harness_identity: false,
        ..SystemPromptConfig::default()
    }
}

/// dsh's `StepwiseToolAdapter`: a call to `work` for each of the first
/// `steps` calls, then `all done`.
fn stepwise(steps: usize) -> Script {
    Box::new(move |_, number| {
        if number < steps {
            Ok(answer(
                &[
                    Block::Text(format!("step {number}")),
                    Block::ToolCall(ToolCall {
                        id: format!("c{number}"),
                        name: "work".into(),
                        arguments: format!(r#"{{"i":{number}}}"#),
                    }),
                ],
                FinishReason::ToolCalls,
            ))
        } else {
            Ok(answer(
                &[Block::Text("all done".into())],
                FinishReason::Stop,
            ))
        }
    })
}

/// dsh's loop-repro harness: a 400-token window, and compaction at half
/// of it with a 50-token tail (`compaction-loop-repro.spec.ts:154-165`).
async fn repro() -> Looped {
    looped(
        json!({ "auto": true, "headroomTokens": 0, "thresholdRatio": 0.5, "retainTokens": 50,
                "maxTokens": 8192, "compactionRetries": 1 }),
        Scripted::new(400, "unused", stepwise(8)),
        Some(Arc::new(Repro)),
        Vec::new(),
        quiet(),
        None,
    )
    .await
}

fn of_type<'a>(events: &'a [Entry], kind: &str) -> Vec<&'a Entry> {
    events
        .iter()
        .filter(|entry| entry.event.event_type() == kind)
        .collect()
}

fn ended_completed(session: &Session) -> bool {
    matches!(
        session.events().last().map(|entry| &entry.event),
        Some(SessionEvent::TurnEnd(end)) if end.reason == TurnEndReason::Completed
    )
}

fn step_of(entry: &Entry) -> u64 {
    serde_json::to_value(entry).unwrap()["data"]["step"]
        .as_u64()
        .unwrap()
}

/// dsh: "runs automatic pressure between the completed tool step and the
/// next step" (`compaction-loop-repro.spec.ts:232`).
#[tokio::test]
async fn pressure_compacts_between_a_finished_tool_step_and_the_next() {
    let looped = repro().await;
    let session = looped.run("post-step-order", "do tool work").await;
    let events = session.events();
    let start = of_type(&events, "compaction/start")[0].seq;
    let result = events
        .iter()
        .rfind(|entry| entry.event.event_type() == "tool/result" && entry.seq < start)
        .expect("a tool result before the compaction");
    let step = step_of(result);
    let step_end = events
        .iter()
        .find(|entry| {
            entry.event.event_type() == "step/end"
                && step_of(entry) == step
                && entry.seq > result.seq
        })
        .unwrap();
    let next_start = events
        .iter()
        .find(|entry| {
            entry.event.event_type() == "step/start"
                && step_of(entry) == step + 1
                && entry.seq > start
        })
        .unwrap();
    assert!(result.seq < start && step_end.seq < start && start < next_start.seq);
    assert!(ended_completed(&session));
}

/// dsh: "the head checkpoint the loop lands is a balanced cut on both
/// sides" (`compaction-loop-repro.spec.ts:264`).
#[tokio::test]
async fn each_checkpoint_the_loop_lands_is_balanced_on_both_sides() {
    let looped = repro().await;
    let session = looped.run("repro", "do a long multi-step task").await;
    let events = session.events();
    let checkpoints: Vec<_> = events
        .iter()
        .filter(|entry| {
            matches!(&entry.event, SessionEvent::UserMessage { surface, .. }
                if matches!(surface.op, karaka_session::SurfaceOp::Replace { .. }))
        })
        .collect();
    assert!(!checkpoints.is_empty());
    let nodes = session.surface_nodes();
    for checkpoint in checkpoints {
        if !nodes.contains(&checkpoint.seq) {
            continue;
        }
        assert!(tool_pairing_balanced_before(&session, checkpoint.seq).unwrap());
        assert!(tool_pairing_balanced_after(&session, checkpoint.seq).unwrap());
    }
    assert!(ended_completed(&session));
}

/// dsh's `overflowHistorySeed`: two closed turns of long history, the
/// first with a sentinel.
fn overflow_history_seed() -> Vec<Entry> {
    let store = SessionStore::new();
    let session = store.create(SessionId::new("seed")).unwrap();
    for turn in 1..=2u64 {
        let sentinel = if turn == 1 {
            "OLD HISTORY SENTINEL"
        } else {
            "RECENT HISTORY"
        };
        session.append(SessionEvent::turn_start(turn)).unwrap();
        session
            .append(SessionEvent::user(UserMessage::text(
                format!("seed-{turn}"),
                UserSource::user(),
                format!("{sentinel} {}", "old context ".repeat(200)),
            )))
            .unwrap();
        session.append(SessionEvent::step_start(turn, 1)).unwrap();
        let mut data = karaka_session::AssistantMessageData::from_response(
            format!("seed-answer-{turn}"),
            turn,
            1,
            "mock",
            "mock",
            &karaka_model::Response {
                message: Message {
                    role: karaka_model::Role::Assistant,
                    content: vec![Block::Text(format!(
                        "historical response {turn} {}",
                        "detail ".repeat(200)
                    ))],
                },
                finish: FinishReason::Stop,
                usage: None,
            },
        );
        data.stream = Vec::new();
        session.append(SessionEvent::assistant(data)).unwrap();
        session.append(SessionEvent::step_end(turn, 1)).unwrap();
        session
            .append(SessionEvent::turn_end(turn, TurnEndReason::Completed))
            .unwrap();
    }
    session.events()
}

/// The first conversation request overflows; then, with `transient`, the
/// second fails as a server outage; then it answers. (dsh:
/// `OverflowRecoveryAdapter`.)
fn overflow_once(transient: bool) -> Script {
    Box::new(move |_, number| match number {
        0 => Err(ModelError::new(
            ErrorKind::ContextWindowExceeded,
            "request too large for model context",
        )),
        1 if transient => Err(ModelError::new(
            ErrorKind::Unavailable,
            "temporary provider outage",
        )),
        _ => Ok(answer(
            &[Block::Text("recovered".into())],
            FinishReason::Stop,
        )),
    })
}

fn overflow_config() -> Value {
    json!({ "headroomTokens": 0, "thresholdRatio": 1, "retainTokens": 100, "maxTokens": 64,
            "compactionRetries": 0, "maxOverflowRetries": 1 })
}

fn text_of(request: &Request) -> String {
    format!("{:?}", request.messages)
}

/// dsh: "force-compacts a thrown overflow within the retried step"
/// (`compaction-loop-repro.spec.ts:374`).
#[tokio::test]
async fn an_overflow_is_compacted_and_retried_within_its_step() {
    let model = Scripted::new(128, "RECOVERY CHECKPOINT", overflow_once(false));
    let looped = looped(
        overflow_config(),
        Arc::clone(&model),
        None,
        Vec::new(),
        quiet(),
        Some(("overflow-thrown", overflow_history_seed())),
    )
    .await;
    let session = looped.run("overflow-thrown", "continue from history").await;

    let conversation = model.conversation.lock().unwrap().clone();
    let summaries = model.summaries.lock().unwrap().clone();
    assert_eq!(conversation.len(), 2);
    assert_eq!(summaries.len(), 1);
    let instruction = text_of(&summaries[0]);
    assert!(instruction.contains("Write concise English engineering prose."));
    assert!(text_of(&conversation[0]).contains("OLD HISTORY SENTINEL"));
    let retry = text_of(&conversation[1]);
    assert!(retry.contains("RECOVERY CHECKPOINT"));
    assert!(!retry.contains("OLD HISTORY SENTINEL"));

    let events = session.events();
    let in_turn_3 = |kind: &str| {
        events
            .iter()
            .find(|entry| {
                entry.event.event_type() == kind
                    && serde_json::to_value(entry).unwrap()["data"]["turn"] == 3
            })
            .unwrap()
            .seq
    };
    let (step_start, step_end) = (in_turn_3("step/start"), in_turn_3("step/end"));
    let compaction: Vec<&Entry> = events
        .iter()
        .filter(|entry| entry.event.event_type().starts_with("compaction/"))
        .collect();
    assert_eq!(
        compaction
            .iter()
            .map(|entry| entry.event.event_type())
            .collect::<Vec<_>>(),
        ["compaction/start", "compaction/summary", "compaction/end"]
    );
    assert!(
        compaction
            .iter()
            .all(|entry| entry.seq > step_start && entry.seq < step_end)
    );
    assert_eq!(
        of_type(&events, "step/start")
            .iter()
            .filter(|entry| serde_json::to_value(entry).unwrap()["data"]["turn"] == 3)
            .count(),
        1
    );
    assert!(ended_completed(&session));
}

/// dsh: "keeps context-overflow and transient retry budgets independent
/// in one sequence" (`compaction-loop-repro.spec.ts:454`).
#[tokio::test]
async fn overflow_recovery_and_transient_retries_keep_their_own_budgets() {
    let mut model = Scripted::new(128, "RECOVERY CHECKPOINT", overflow_once(true));
    Arc::get_mut(&mut model).unwrap().retry = RetryPolicyConfig {
        max_retries: Some(1),
        backoff: Some(karaka_model::BackoffConfig {
            initial_delay_ms: Some(1.0),
            max_delay_ms: Some(1.0),
            jitter_ratio: Some(0.0),
        }),
        ..RetryPolicyConfig::default()
    }
    .resolve("compaction test provider retryPolicy")
    .unwrap();
    let looped = looped(
        overflow_config(),
        Arc::clone(&model),
        None,
        vec![Box::new(RetryPlugin::new())],
        quiet(),
        Some(("alternating-recovery", overflow_history_seed())),
    )
    .await;
    let session = looped
        .run("alternating-recovery", "continue from history")
        .await;

    assert_eq!(model.conversation.lock().unwrap().len(), 3);
    assert_eq!(model.summaries.lock().unwrap().len(), 1);
    let events = session.events();
    let retries = of_type(&events, "llm/retry");
    assert_eq!(retries.len(), 1);
    let retry = serde_json::to_value(retries[0]).unwrap()["data"].clone();
    assert_eq!(
        (
            retry["turn"].clone(),
            retry["step"].clone(),
            retry["retry"].clone()
        ),
        (json!(3), json!(1), json!(1))
    );
    assert_eq!(
        retry["failure"],
        json!({ "message": "temporary provider outage", "code": "SERVER" })
    );
    assert!(ended_completed(&session));
}

/// A temporary directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// dsh: "retains required cwd in the first request after proactive
/// compaction with optional context disabled"
/// (`runtime-context-admission.spec.ts:41`).
#[tokio::test]
async fn the_working_directory_is_shown_again_after_compaction_shadows_it() {
    let root = std::env::temp_dir().join(format!(
        "karaka-compaction-admission-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let root = Scratch(root.canonicalize().unwrap());
    let directory = root.0.display().to_string();
    // A tool call first, then the answer.
    let model = Scripted::new(
        2_048,
        "Earlier work completed.",
        Box::new(|_, number| {
            if number == 0 {
                Ok(answer(
                    &[Block::ToolCall(ToolCall {
                        id: "work-call".into(),
                        name: "work".into(),
                        arguments: "{}".into(),
                    })],
                    FinishReason::ToolCalls,
                ))
            } else {
                Ok(answer(
                    &[Block::Text("TASK COMPLETE".into())],
                    FinishReason::Stop,
                ))
            }
        }),
    );
    let looped = looped(
        json!({ "auto": true, "thresholdRatio": 0.5, "headroomTokens": 0, "retainTokens": 20,
                "maxTokens": 32, "compactionRetries": 0 }),
        Arc::clone(&model),
        None,
        vec![
            Box::new(LocalFsPlugin::default()),
            Box::new(WorkingDirectoryPlugin::new(WorkingDirectoryConfig {
                default_directory: Some(directory.clone()),
            })),
        ],
        SystemPromptConfig {
            include_harness_identity: false,
            include_runtime_context: false,
            ..SystemPromptConfig::default()
        },
        None,
    )
    .await;
    let session = looped
        .run(
            "compaction-admission",
            &format!(
                "{}Do work once, then finish.",
                "Old context evidence. ".repeat(700)
            ),
        )
        .await;

    let events = session.events();
    let summary = of_type(&events, "compaction/summary");
    assert_eq!(summary.len(), 1);
    let shadowed = serde_json::to_value(summary[0]).unwrap()["data"]["shadowedSeqs"].clone();
    let snapshots: Vec<&Entry> = events
        .iter()
        .filter(|entry| {
            matches!(&entry.event, SessionEvent::UserMessage { message, .. }
                if matches!(message.source, UserSource::RuntimeContext(_)))
        })
        .collect();
    assert_eq!(snapshots.len(), 2);
    assert!(
        shadowed
            .as_array()
            .unwrap()
            .contains(&json!(snapshots[0].seq.0))
    );
    assert_eq!(model.summaries.lock().unwrap().len(), 1);
    let conversation = model.conversation.lock().unwrap().clone();
    assert_eq!(conversation.len(), 2);
    let quoted = serde_json::to_string(&directory).unwrap();
    for request in &conversation {
        assert!(
            text_of(request).contains(&quoted.replace('"', "\\\""))
                || text_of(request).contains(&directory)
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(
                |entry| matches!(&entry.event, SessionEvent::UserMessage { message, .. }
                if matches!(message.source, UserSource::User(_)))
            )
            .count(),
        1
    );
    assert!(ended_completed(&session));
}

/// A tool that answers with 3,000 characters.
struct Big;

impl Tool for Big {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "big".into(),
            description: "prints a lot".into(),
            parameters: r#"{"type":"object"}"#.into(),
        }
    }

    fn execute<'a>(&'a self, _: Value, _: ToolRun) -> ToolFuture<'a> {
        Box::pin(async { ToolOutput::ok("X".repeat(3_000)) })
    }
}

/// With the pruner mounted, pressure after an oversized result prunes it
/// before the next step, and the pruned surface needs no summary: the
/// model-free pass first, as compaction-basic runs it
/// (`compaction-basic/src/index.ts:321-327`).
#[tokio::test]
async fn an_oversized_result_is_pruned_before_the_next_step() {
    let model = Scripted::new(
        1_000,
        "unused",
        Box::new(|_, number| {
            if number == 0 {
                Ok(answer(
                    &[Block::ToolCall(ToolCall {
                        id: "big-call".into(),
                        name: "big".into(),
                        arguments: "{}".into(),
                    })],
                    FinishReason::ToolCalls,
                ))
            } else {
                Ok(answer(&[Block::Text("done".into())], FinishReason::Stop))
            }
        }),
    );
    let looped = looped_pruning(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.5, "retainTokens": 50 }),
        Arc::clone(&model),
        None,
        Vec::new(),
        quiet(),
        None,
        true,
    )
    .await;
    looped
        .runtime
        .get::<ToolRegistry>()
        .register(Arc::new(Big))
        .unwrap();
    let session = looped.run("pruned", "run the big tool").await;

    let events = session.events();
    assert_eq!(of_type(&events, "compaction/prune").len(), 1);
    assert!(of_type(&events, "compaction/summary").is_empty());
    assert!(model.summaries.lock().unwrap().is_empty());
    let conversation = model.conversation.lock().unwrap().clone();
    assert_eq!(conversation.len(), 2);
    assert!(!text_of(&conversation[0]).contains("tool result middle pruned"));
    let second = text_of(&conversation[1]);
    assert!(second.contains("tool result middle pruned"), "{second}");
    assert!(!second.contains(&"X".repeat(3_000)));
    assert!(ended_completed(&session));
}
