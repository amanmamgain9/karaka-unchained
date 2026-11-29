//! Compacting on its own, from dsh's `compaction-basic.spec.ts`,
//! "automatic listener and loader composition" (`:1675-2173`): the
//! plugin's pre-step listener and request-error handler, run through the
//! hook ports as the loop runs them, with a fake summarizer.
//!
//! Not ported: a backend that reports success without replacing anything
//! (`:1960`), which mocks `compactIfNeeded`; non-`Error` failures; the
//! pruner's cases (step E); and plugin disposal, since Karaka's plugins
//! never unload. The count's resets, on an answer and on idle, are
//! Karaka's own cases for dsh's two listeners (`index.ts:178-188`).

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use karaka_agent::{
    Agent, Cancellation, FrameListener, FrameListeners, FrameSubscription, HookFuture, InboxError,
    ModelSelection, Next, PreStep, PreStepDecision, PreStepHooks, RequestError, RequestErrorAction,
    RequestErrorHandler, RequestErrorHooks, WhenIdle, cancellation,
};
use karaka_compaction::{
    CompactionHooksPlugin, tool_pairing_balanced_after, tool_pairing_balanced_before,
};
use karaka_compaction_basic::{CompactionBasicPlugin, Level, Summarizer, resolve_config};
use karaka_compaction_tool_result_pruner::ToolResultPrunerPlugin;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId, Runtime};
use karaka_model::{ModelRegistry, ModelsPlugin, RetryPolicy};
use karaka_session::{
    CancelCause, Failure, Session, SessionId, SessionStore, SessionsPlugin, UserMessage,
};
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_token_meter::{TokenMeter, TokenMeterPlugin};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// The two hook ports the loop provides, for a runtime without one.
struct HookPorts;

impl Plugin for HookPorts {
    fn name(&self) -> &str {
        "hook-ports"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![
            PortId::of::<PreStepHooks>(),
            PortId::of::<RequestErrorHooks>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        ctx.provide(Arc::new(PreStepHooks::new()));
        ctx.provide(Arc::new(RequestErrorHooks::new()));
        Ok(())
    }
}

struct Hooked {
    _runtime: Runtime,
    sessions: Arc<SessionStore>,
    models: Arc<ModelRegistry>,
    meter: Arc<TokenMeter>,
    pre_step: Arc<PreStepHooks>,
    errors: Arc<RequestErrorHooks>,
    fake: Arc<Fake>,
    lines: Arc<Mutex<Vec<(Level, String)>>>,
}

impl Hooked {
    fn warnings(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, _)| *level == Level::Warn)
            .map(|(_, line)| line.clone())
            .collect()
    }
}

/// The plugin with `config`, [`MODEL`] routed to a model with `window`
/// and `default_max_tokens`, and a fake summarizer.
async fn hooked(config: Value, window: Option<u64>, default_max_tokens: Option<u32>) -> Hooked {
    hooked_with(config, window, default_max_tokens, false).await
}

/// [`hooked`], with the tool-result pruner mounted, at [`prune_config`],
/// when `pruning`.
async fn hooked_with(
    config: Value,
    window: Option<u64>,
    default_max_tokens: Option<u32>,
    pruning: bool,
) -> Hooked {
    let fake = Fake::new();
    let lines: Arc<Mutex<Vec<(Level, String)>>> = Arc::default();
    let heard = Arc::clone(&lines);
    let plugin = CompactionBasicPlugin::new(resolve_config(&config).unwrap())
        .with_summarizer(Arc::clone(&fake) as Arc<dyn Summarizer>)
        .on_log(Arc::new(move |level, line: &str| {
            heard.lock().unwrap().push((level, line.to_owned()));
        }));
    let plugin = if pruning {
        plugin.with_tool_result_pruner()
    } else {
        plugin
    };
    let mut plugins: Vec<Box<dyn karaka_kernel::DynPlugin>> = Vec::new();
    if pruning {
        plugins.push(Box::new(ToolResultPrunerPlugin::new(prune_config())));
    }
    plugins.extend::<Vec<Box<dyn karaka_kernel::DynPlugin>>>(vec![
        Box::new(plugin),
        Box::new(HookPorts),
        Box::new(SessionsPlugin),
        Box::new(SessionProjectionsPlugin),
        Box::new(TokenMeterPlugin),
        Box::new(ModelsPlugin),
        Box::new(CompactionHooksPlugin),
    ]);
    let runtime = Runtime::start(plugins).await.expect("the runtime starts");
    let models = runtime.get::<ModelRegistry>();
    models
        .register(
            MODEL,
            Arc::new(Windowed {
                window,
                default_max_tokens,
                replies: Mutex::default(),
                requests: Mutex::default(),
            }),
        )
        .unwrap();
    Hooked {
        sessions: runtime.get::<SessionStore>(),
        meter: runtime.get::<TokenMeter>(),
        pre_step: runtime.get::<PreStepHooks>(),
        errors: runtime.get::<RequestErrorHooks>(),
        models,
        fake,
        lines,
        _runtime: runtime,
    }
}

fn pressure() -> Value {
    json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.5, "retainTokens": 180 })
}

/// dsh's `preStep`: the chain for an empty step of `agent`.
async fn pre_step(
    hooked: &Hooked,
    agent: &Arc<dyn Agent>,
    cancel: Cancellation,
) -> PreStepDecision {
    let step = PreStep {
        agent: Arc::clone(agent),
        messages: Vec::new(),
        turn: 1,
        step: 1,
        cancel,
    };
    hooked.pre_step.run(&step).await.unwrap()
}

/// dsh's `recover`: the request-error chain for a failure with `code`.
async fn recover(
    hooked: &Hooked,
    agent: &Arc<dyn Agent>,
    session: &Session,
    code: &str,
    cancel: Cancellation,
) -> Result<bool, String> {
    let error = RequestError {
        agent: Arc::clone(agent),
        session: session.clone(),
        turn: 1,
        step: 1,
        provider: "test".into(),
        failure: Failure {
            message: "provider overflow".into(),
            code: code.into(),
            status: None,
            provider_retry_after_ms: None,
            request_id: None,
            offload_images: None,
        },
        retry_policy: RetryPolicy::default(),
        cancel,
    };
    hooked
        .errors
        .run(&error)
        .await
        .map(|action| action == Some(RequestErrorAction::Retry))
        .map_err(|error| error.to_string())
}

const OVERFLOW: &str = "CONTEXT_WINDOW_EXCEEDED";

fn live() -> Cancellation {
    // The switch is dropped unflipped, so it never cancels.
    cancellation().1
}

fn summaries(session: &Session) -> usize {
    session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == "compaction/summary")
        .count()
}

fn starts(session: &Session) -> usize {
    session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == "compaction/start")
        .count()
}

/// dsh: "compacts before a step above threshold using the durable routed
/// model and remains idle below it" (`:1703`).
#[tokio::test]
async fn compacts_before_a_step_above_the_threshold_and_not_below() {
    let hooked = hooked(pressure(), Some(1_000), None).await;
    let pressured = conversation_in(&hooked.sessions, 4, None, None);
    let decision = pre_step(&hooked, &routed(&pressured), live()).await;
    assert_eq!(decision, PreStepDecision::Enter { messages: vec![] });
    assert_eq!(summaries(&pressured), 1);
    let small = conversation_in(&hooked.sessions, 1, None, None);
    pre_step(&hooked, &routed(&small), live()).await;
    assert_eq!(starts(&small), 0);
    assert_eq!(hooked.fake.calls().len(), 1);
    // What landed is said.
    let lines = hooked.lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, Level::Info);
    assert!(
        lines[0]
            .1
            .starts_with("compaction (step pressure): shadowed "),
        "{lines:?}"
    );
}

/// dsh: "skips pre-step pressure when the step signal is already aborted"
/// (`:1721`).
#[tokio::test]
async fn skips_pressure_when_the_step_is_already_cancelled() {
    let hooked = hooked(pressure(), Some(1_000), None).await;
    let session = conversation_in(&hooked.sessions, 4, None, None);
    let (switch, cancel) = cancellation();
    switch.cancel(CancelCause::User);
    let decision = pre_step(&hooked, &routed(&session), cancel).await;
    assert_eq!(decision, PreStepDecision::Enter { messages: vec![] });
    assert_eq!(starts(&session), 0);
    assert!(hooked.fake.calls().is_empty());
}

/// dsh: "warns and continues after operational failures" (`:1739`).
#[tokio::test]
async fn warns_and_continues_after_a_failure() {
    let hooked = hooked(pressure(), Some(1_000), None).await;
    hooked.fake.fail("temporary failure");
    let session = conversation_in(&hooked.sessions, 4, None, None);
    let decision = pre_step(&hooked, &routed(&session), live()).await;
    assert_eq!(decision, PreStepDecision::Enter { messages: vec![] });
    assert_eq!(
        hooked.warnings(),
        ["step compaction failed: temporary failure; continuing the turn"]
    );
    assert_eq!(summaries(&session), 0);
}

/// dsh: "warns once per routed target when proactive pressure has no
/// context metadata" (`:1757`) and "when absolute retention exceeds its
/// resolved threshold" (`:1782`).
#[tokio::test]
async fn warns_once_a_target_for_a_policy_its_window_cant_hold() {
    let hooked = hooked(pressure(), None, None).await;
    let session = conversation_in(&hooked.sessions, 4, None, None);
    pre_step(&hooked, &routed(&session), live()).await;
    pre_step(&hooked, &routed(&session), live()).await;
    assert_eq!(
        hooked.warnings(),
        [
            "step compaction failed: compaction-basic: no context capacity for test-model/test-model; configure contextWindow on that adapter model; continuing the turn"
        ]
    );

    let hooked = hooked_retaining(500).await;
    let session = conversation_in(&hooked.sessions, 4, None, None);
    pre_step(&hooked, &routed(&session), live()).await;
    pre_step(&hooked, &routed(&session), live()).await;
    assert_eq!(hooked.warnings().len(), 1);
    assert!(
        hooked.warnings()[0].contains("retainTokens (500) must be less than threshold tokens 500"),
        "{:?}",
        hooked.warnings()
    );
}

async fn hooked_retaining(retain: u64) -> Hooked {
    hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.5, "retainTokens": retain }),
        Some(1_000),
        None,
    )
    .await
}

/// dsh: "warns once and continues when the output reserve is %i for a
/// 1,000-token window" (`:1807`).
#[tokio::test]
async fn warns_once_when_the_routes_limit_leaves_no_budget() {
    for limit in [1_000, 1_500] {
        let hooked = hooked(json!({}), Some(1_000), Some(limit)).await;
        let session = conversation_in(&hooked.sessions, 4, None, None);
        let before = session.events();
        for _ in 0..2 {
            let decision = pre_step(&hooked, &routed(&session), live()).await;
            assert_eq!(decision, PreStepDecision::Enter { messages: vec![] });
        }
        let warnings = hooked.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(&format!("reserves {limit} completion tokens")));
        assert!(warnings[0].contains(
            "configure the adapter model's contextWindow above the effective request maxTokens"
        ));
        assert_eq!(session.events(), before);
        assert!(hooked.fake.calls().is_empty());
    }
}

/// dsh: "force-compacts below normal pressure for canonical overflow and
/// retries only after replacement" (`:1828`).
#[tokio::test]
async fn an_overflow_forces_a_compaction_below_the_threshold_and_retries() {
    let hooked = hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 1, "retainTokens": 900 }),
        Some(10_000),
        None,
    )
    .await;
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let generation = session.surface_generation();
    let retained = *session.surface_nodes().last().unwrap();
    assert!(hooked.meter.measure(&session, None).unwrap().total_tokens < 10_000);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(session.surface_generation(), generation + 1);
    assert_eq!(summaries(&session), 1);
    assert!(session.surface_nodes().contains(&retained));
    let lines = hooked.lines.lock().unwrap().clone();
    assert!(
        lines[0]
            .1
            .starts_with("compaction (context overflow recovery): shadowed ")
    );
}

/// dsh: "preserves the newest whole tool-call/result pair during forced
/// overflow compaction" (`:1939`).
#[tokio::test]
async fn an_overflow_keeps_the_newest_tool_pair_whole() {
    let hooked = hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 1, "retainTokens": 90 }),
        Some(1_000),
        None,
    )
    .await;
    let session = tool_conversation_in(&hooked.sessions);
    let nodes = session.surface_nodes();
    let (assistant, result) = (nodes[nodes.len() - 2], nodes[nodes.len() - 1]);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(true)
    );
    let now = session.surface_nodes();
    assert!(now.contains(&assistant) && now.contains(&result));
    assert!(tool_pairing_balanced_before(&session, assistant).unwrap());
    assert!(tool_pairing_balanced_after(&session, result).unwrap());
}

/// Counts the chain's tail, and fails as dsh's downstream listener does.
struct Downstream(Mutex<usize>);

impl RequestErrorHandler for Downstream {
    fn handle<'a>(&'a self, _: &'a RequestError, _: Next<'a>) -> HookFuture<'a> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { Err("downstream recovery failed".into()) })
    }
}

/// dsh: "delegates downstream exactly once when no replacement is
/// available" (`:1980`) and "preserves the original provider error when
/// recovery throws" (`:2000`).
#[tokio::test]
async fn without_a_reduction_the_rest_of_the_chain_decides_once() {
    let hooked = hooked(json!({}), Some(1_000), None).await;
    let downstream = Arc::new(Downstream(Mutex::new(0)));
    hooked
        .errors
        .register(Arc::clone(&downstream) as Arc<dyn RequestErrorHandler>);
    let pair = single_tool_pair_in(&hooked.sessions, "pair", true);
    assert_eq!(
        recover(&hooked, &routed(&pair), &pair, OVERFLOW, live()).await,
        Err("downstream recovery failed".into())
    );
    assert_eq!(*downstream.0.lock().unwrap(), 1);

    hooked.fake.fail("summary unavailable");
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let generation = session.surface_generation();
    assert!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live())
            .await
            .is_err()
    );
    assert_eq!(*downstream.0.lock().unwrap(), 2);
    assert_eq!(session.surface_generation(), generation);
    assert_eq!(
        hooked.warnings(),
        [
            "context-overflow compaction failed: summary unavailable; preserving the original request error"
        ]
    );
}

/// dsh: "recovers an overflow for an unlisted routed model" (`:2042`) and
/// "delegates canonical overflow when no durable routed target exists"
/// (`:2054`).
#[tokio::test]
async fn an_overflow_needs_a_routed_request_only() {
    let hooked = hooked(json!({}), Some(1_000), None).await;
    hooked
        .models
        .register("unknown-routed-provider", Windowed::new(None))
        .unwrap();
    let session = conversation_in(&hooked.sessions, 2, None, None);
    let unlisted = agent(
        &session,
        Some(("unknown-routed-provider", "unknown-routed-model")),
    );
    assert_eq!(
        recover(&hooked, &unlisted, &session, OVERFLOW, live()).await,
        Ok(true)
    );

    let headerless = hooked
        .sessions
        .create(SessionId::new("headerless-overflow"))
        .unwrap();
    push(&headerless, "turn/start", json!({ "turn": 1 }), false);
    assert_eq!(
        recover(&hooked, &routed(&headerless), &headerless, OVERFLOW, live()).await,
        Ok(false)
    );
}

/// dsh: "honors retry caps and ignores non-context failures" (`:2065`) and
/// "applies the routed model override to the overflow retry cap" (`:2078`).
#[tokio::test]
async fn the_retry_cap_holds_and_other_failures_pass() {
    let hooked = hooked(json!({ "maxOverflowRetries": 1 }), Some(1_000), None).await;
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let owner = routed(&session);
    assert_eq!(
        recover(&hooked, &owner, &session, "RATE_LIMIT", live()).await,
        Ok(false)
    );
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(true)
    );
    let calls = hooked.fake.calls().len();
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(false)
    );
    assert_eq!(hooked.fake.calls().len(), calls);

    let hooked = hooked_with_override().await;
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let owner = routed(&session);
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(false)
    );
}

async fn hooked_with_override() -> Hooked {
    hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "maxOverflowRetries": 2,
                "modelPolicies": [{ "provider": MODEL, "model": MODEL, "maxOverflowRetries": 1 }] }),
        Some(1_000),
        None,
    )
    .await
}

/// dsh: "does not retry when cancellation lands during an awaited
/// compaction" (`:2099`).
#[tokio::test]
async fn a_cancel_during_the_compaction_prevents_the_retry() {
    let hooked = hooked(json!({}), Some(1_000), None).await;
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let generation = session.surface_generation();
    let (switch, cancel) = cancellation();
    let switch = Arc::new(Mutex::new(Some(switch)));
    let flip = Arc::clone(&switch);
    *hooked.fake.mutate.lock().unwrap() = Some(Box::new(move || {
        if let Some(switch) = flip.lock().unwrap().as_ref() {
            switch.cancel(CancelCause::User);
        }
    }));
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, cancel).await,
        Ok(false)
    );
    assert_eq!(session.surface_generation(), generation + 1);
}

/// dsh: "maxOverflowRetries:0 disables recovery without disabling
/// post-step pressure" (`:2111`).
#[tokio::test]
async fn no_overflow_retries_leaves_pressure_on() {
    let hooked = hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "maxOverflowRetries": 0,
                "thresholdRatio": 0.5, "retainTokens": 180 }),
        Some(1_000),
        None,
    )
    .await;
    let session = conversation_in(&hooked.sessions, 4, None, None);
    pre_step(&hooked, &routed(&session), live()).await;
    assert_eq!(summaries(&session), 1);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(false)
    );
    assert_eq!(summaries(&session), 1);
}

/// dsh: "auto:false installs neither automatic listener" (`:2128`).
#[tokio::test]
async fn auto_off_registers_neither_trigger() {
    let hooked = hooked(
        json!({ "headroomTokens": 0, "maxTokens": 8192, "auto": false,
                "thresholdRatio": 0.5, "retainTokens": 180 }),
        Some(1_000),
        None,
    )
    .await;
    assert!(hooked.errors.is_empty());
    let session = conversation_in(&hooked.sessions, 4, None, None);
    pre_step(&hooked, &routed(&session), live()).await;
    assert_eq!(starts(&session), 0);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(false)
    );
}

/// An answer starts the count again: "a successful response starts a
/// fresh overflow-recovery sequence" (`index.ts:182-188`).
#[tokio::test]
async fn an_answer_starts_the_overflow_count_again() {
    let hooked = hooked(json!({ "maxOverflowRetries": 1 }), Some(1_000), None).await;
    let session = conversation_in(&hooked.sessions, 3, None, None);
    let owner = routed(&session);
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(false)
    );
    push(
        &session,
        "step/start",
        json!({ "turn": 4, "step": 1 }),
        false,
    );
    push(
        &session,
        "assistant/message",
        json!({ "turn": 4, "step": 1, "stream": [], "message": { "id": "answer", "role": "assistant",
                "content": [{ "type": "text", "text": "answered" }],
                "source": { "kind": "model", "provider": MODEL, "model": MODEL } } }),
        true,
    );
    push(&session, "step/end", json!({ "turn": 4, "step": 1 }), false);
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(true)
    );
}

/// An agent that goes idle when told to.
struct Settles {
    id: SessionId,
    idle: Arc<Notify>,
    frames: FrameListeners,
}

impl Agent for Settles {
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
        let idle = Arc::clone(&self.idle);
        Box::pin(async move { idle.notified().await })
    }
    fn subscribe(&self, listener: FrameListener) -> FrameSubscription {
        self.frames.subscribe(listener)
    }
    fn request_target(&self) -> Option<ModelSelection> {
        Some(ModelSelection {
            provider: MODEL.into(),
            model: MODEL.into(),
            reasoning_effort: None,
        })
    }
}

/// Going idle starts the count again (dsh: `agent/status` idle,
/// `index.ts:178-180`).
#[tokio::test]
async fn going_idle_starts_the_overflow_count_again() {
    let hooked = hooked(json!({ "maxOverflowRetries": 1 }), Some(1_000), None).await;
    let session = conversation_in(&hooked.sessions, 4, None, None);
    let idle = Arc::new(Notify::new());
    let owner: Arc<dyn Agent> = Arc::new(Settles {
        id: session.id().clone(),
        idle: Arc::clone(&idle),
        frames: FrameListeners::new(),
    });
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(
        recover(&hooked, &owner, &session, OVERFLOW, live()).await,
        Ok(false)
    );
    // Let the waiter start waiting, then go idle, and let it hear.
    tokio::task::yield_now().await;
    idle.notify_waiters();
    tokio::task::yield_now().await;
    // More history, so there is something new to compact.
    push(
        &session,
        "user/message",
        user_message(&"later history ".repeat(100)),
        true,
    );
    push(
        &session,
        "user/message",
        user_message(&"latest history ".repeat(100)),
        true,
    );
    let third = recover(&hooked, &owner, &session, OVERFLOW, live()).await;
    assert_eq!(third, Ok(true), "{:?}", hooked.lines.lock().unwrap());
}

fn forced() -> Value {
    json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 1, "retainTokens": 900 })
}

fn tool_results(session: &Session) -> usize {
    session
        .events()
        .iter()
        .filter(|entry| entry.event.event_type() == "tool/result")
        .count()
}

/// dsh: "authorizes overflow retry when pruning alone advances an
/// indivisible surface" (`:1849`).
#[tokio::test]
async fn a_prune_alone_is_reason_enough_to_retry_an_overflow() {
    let hooked = hooked_with(forced(), Some(10_000), None, true).await;
    let session = oversized_tool_result_in(&hooked.sessions, 3_000, false);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(session.surface_generation(), 1);
    assert_eq!(summaries(&session), 0);
    assert!(hooked.fake.calls().is_empty());
}

/// dsh: "continues overflow recovery with summarization on the pruned
/// surface" (`:1870`).
#[tokio::test]
async fn an_overflow_summarizes_the_pruned_surface() {
    let hooked = hooked_with(forced(), Some(10_000), None, true).await;
    let session = tool_conversation_in(&hooked.sessions);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(summaries(&session), 1);
    let calls = hooked.fake.calls();
    assert_eq!(calls.len(), 1);
    assert!(summarized_text(&calls[0].0).contains("tool result middle pruned"));
}

/// dsh: "retries from a durable prune when later overflow summarization
/// throws" (`:1891`).
#[tokio::test]
async fn a_prune_that_landed_still_retries_when_the_summary_fails() {
    let hooked = hooked_with(forced(), Some(10_000), None, true).await;
    hooked.fake.fail("summary unavailable after prune");
    let session = oversized_tool_result_in(&hooked.sessions, 3_000, true);
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, live()).await,
        Ok(true)
    );
    assert_eq!(session.surface_generation(), 1);
    assert_eq!(tool_results(&session), 2);
    let end = session
        .events()
        .iter()
        .rev()
        .find(|entry| entry.event.event_type() == "compaction/end")
        .map(|entry| serde_json::to_value(entry).unwrap()["data"]["error"].clone());
    assert_eq!(end, Some(json!("summary unavailable after prune")));
    assert!(
        hooked
            .warnings()
            .iter()
            .any(|line| line.contains("retrying from the replacement surface"))
    );
}

/// dsh: "lets cancellation win when summary throws after a durable prune"
/// (`:1917`).
#[tokio::test]
async fn a_cancel_wins_over_a_prune_that_landed() {
    let hooked = hooked_with(forced(), Some(10_000), None, true).await;
    hooked.fake.fail("summary cancelled after prune");
    let session = oversized_tool_result_in(&hooked.sessions, 3_000, true);
    let (switch, cancel) = cancellation();
    let switch = Arc::new(Mutex::new(Some(switch)));
    let flip = Arc::clone(&switch);
    *hooked.fake.mutate.lock().unwrap() = Some(Box::new(move || {
        if let Some(switch) = flip.lock().unwrap().as_ref() {
            switch.cancel(CancelCause::User);
        }
    }));
    assert_eq!(
        recover(&hooked, &routed(&session), &session, OVERFLOW, cancel).await,
        Ok(false)
    );
    assert_eq!(session.surface_generation(), 1);
}
