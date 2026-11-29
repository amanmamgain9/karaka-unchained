//! The policy over the real agent loop, with a scripted model: the guard,
//! the step limit, the time budget with its clock stopped while a person
//! answers, and usage delivered to a loopback endpoint.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use karaka_agent::{Agent, Agents};
use karaka_agent_loop::{AgentLoopPlugin, LoopConfig};
use karaka_application_run_policy::{RunPolicy, RunPolicyConfig, RunPolicyPlugin, TIME_LIMIT};
use karaka_identity::{
    ApplicationId, ApplicationOwner, KarakaIdentity, KarakaIdentityPlugin, TenantId, UserId,
};
use karaka_jws::SigningKey;
use karaka_kernel::Runtime;
use karaka_model::{
    Block, Event, EventStream, FinishReason, Model, ModelError, ModelRegistry, ModelsPlugin,
    Request, ToolCall, ToolSchema, Usage, stream_of,
};
use karaka_server_auth::token::{Keys, Party, Purpose, Signer, Verifier};
use karaka_server_auth::{ServiceCredentialsPlugin, ServiceTokens};
use karaka_session::{
    CancelCause, Entry, SessionEvent, SessionId, SessionStore, SessionsPlugin, TurnEndReason,
    UserMessage, UserSource,
};
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_system_prompt::{SystemPromptConfig, SystemPromptPlugin};
use karaka_tools::{Tool, ToolFuture, ToolOutput, ToolRegistry, ToolRun, ToolsPlugin};
use karaka_user_approval::{ApprovalConfig, ApprovalPlugin};
use karaka_user_questions::{
    AnswerFuture, AnswerNext, AskUserQuestionAnswer, QuestionAnswerer, QuestionRequest,
    UserQuestions, UserQuestionsPlugin,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ROUTE: &str = "mock";

/// Plays one reply per call.
struct Scripted {
    replies: Mutex<VecDeque<Vec<Event>>>,
    calls: AtomicUsize,
}

impl Model for Scripted {
    fn provider(&self) -> &str {
        "mock"
    }

    fn stream(&self, _: Request) -> EventStream {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<Event, ModelError>> = match self.replies.lock().unwrap().pop_front()
        {
            Some(events) => events.into_iter().map(Ok).collect(),
            None => vec![Err(ModelError::new(
                karaka_model::ErrorKind::InvalidRequest,
                "the script is exhausted",
            ))],
        };
        Box::pin(futures_util::stream::iter(events))
    }
}

fn usage() -> Usage {
    Usage {
        input_tokens: 10,
        output_tokens: 5,
        ..Usage::default()
    }
}

fn text(answer: &str) -> Vec<Event> {
    stream_of(&[Block::Text(answer.into())], FinishReason::Stop, usage())
}

fn calls(calls: &[(&str, &str, Value)]) -> Vec<Event> {
    let blocks: Vec<Block> = calls
        .iter()
        .map(|(id, name, args)| {
            Block::ToolCall(ToolCall {
                id: (*id).into(),
                name: (*name).into(),
                arguments: args.to_string(),
            })
        })
        .collect();
    stream_of(&blocks, FinishReason::ToolCalls, usage())
}

fn schema(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: format!("The {name} tool."),
        parameters: r#"{"type":"object","properties":{"ms":{"type":"number"}}}"#.into(),
    }
}

/// An application tool that answers `done`, counting its runs.
struct AppTool(Arc<AtomicUsize>);

impl Tool for AppTool {
    fn schema(&self) -> ToolSchema {
        schema("app_tool")
    }

    fn execute<'a>(&'a self, _: Value, _: ToolRun) -> ToolFuture<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { ToolOutput::ok("done") })
    }
}

/// An application tool that runs its own call again, and answers with
/// what that second run got.
struct Replay(Weak<ToolRegistry>);

impl Tool for Replay {
    fn schema(&self) -> ToolSchema {
        schema("replay")
    }

    fn execute<'a>(&'a self, _: Value, run: ToolRun) -> ToolFuture<'a> {
        Box::pin(async move {
            let call = ToolCall {
                id: run.call_id.clone(),
                name: run.name.clone(),
                arguments: "{}".into(),
            };
            let again = self.0.upgrade().unwrap().execute(&call, run.agent).await;
            ToolOutput::ok(format!("again: {}", again.content))
        })
    }
}

/// Works for `ms`, after asking a person first when `ask` is set.
struct Work {
    name: &'static str,
    questions: Weak<UserQuestions>,
}

impl Tool for Work {
    fn schema(&self) -> ToolSchema {
        schema(self.name)
    }

    fn execute<'a>(&'a self, args: Value, run: ToolRun) -> ToolFuture<'a> {
        Box::pin(async move {
            if self.name == "ask_then_work" {
                let questions = serde_json::from_value(json!([{
                    "id": "q", "question": "Go on?", "options": [{ "label": "Yes" }, { "label": "No" }]
                }]))
                .unwrap();
                let request = QuestionRequest {
                    agent: run.agent.clone(),
                    ..QuestionRequest::new(questions)
                };
                if let Err(error) = self.questions.upgrade().unwrap().ask(request).await {
                    return ToolOutput::error(format!("Error: {error}"));
                }
            }
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(ms)).await;
            ToolOutput::ok("worked")
        })
    }
}

/// A person who takes `ms` to answer.
struct Slow(u64);

impl QuestionAnswerer for Slow {
    fn answer<'a>(&'a self, _: &'a QuestionRequest, _: AnswerNext<'a>) -> AnswerFuture<'a> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(self.0)).await;
            Ok(AskUserQuestionAnswer {
                answers: Vec::new(),
            })
        })
    }
}

struct Harness {
    model: Arc<Scripted>,
    store: Arc<SessionStore>,
    agents: Arc<dyn Agents>,
    policy: Arc<RunPolicy>,
    app_runs: Arc<AtomicUsize>,
    lines: Arc<Mutex<Vec<String>>>,
    /// The application's side: Karaka's public key, and its replay cache.
    app_side: Verifier,
    _runtime: Runtime,
}

fn config(usage_url: &str) -> RunPolicyConfig {
    RunPolicyConfig {
        application_id: "app".into(),
        usage_url: usage_url.into(),
        max_steps: 10,
        max_duration_ms: 1000,
        application_tools: vec!["app_tool".into(), "replay".into()],
        request_id_tools: Vec::new(),
    }
}

fn owner() -> ApplicationOwner {
    ApplicationOwner {
        application_id: ApplicationId::new("app"),
        tenant_id: TenantId::new("t1"),
        user_id: UserId::new("u1"),
    }
}

impl Harness {
    async fn new(config: RunPolicyConfig, replies: Vec<Vec<Event>>) -> Self {
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = Arc::clone(&lines);
        // A fresh test key; Karaka is `karaka:local`.
        let der = SigningKey::generate_pkcs8().unwrap();
        let key = SigningKey::from_pkcs8_der(&der).unwrap();
        let app_side = Verifier::new(
            Party::Karaka("local".into()),
            Party::App("app".into()),
            Keys::new([("karaka-1", key.public_key_pem().as_str())]).unwrap(),
        );
        let signer = ServiceTokens::new(
            Some("local"),
            Some(Signer::new("karaka-1", key)),
            Vec::new(),
        )
        .unwrap();
        let runtime = Runtime::start(vec![
            Box::new(ModelsPlugin),
            Box::new(SessionsPlugin),
            Box::new(SessionProjectionsPlugin),
            Box::new(ToolsPlugin),
            Box::new(SystemPromptPlugin::new(SystemPromptConfig::default())),
            Box::new(AgentLoopPlugin::new(LoopConfig::new(ROUTE, "mock-model"))),
            Box::new(KarakaIdentityPlugin::new()),
            Box::new(UserQuestionsPlugin),
            Box::new(ApprovalPlugin::new(ApprovalConfig::default())),
            Box::new(ServiceCredentialsPlugin::with(Arc::new(signer))),
            Box::new(
                RunPolicyPlugin::new(config).on_log(Arc::new(move |line: &str| {
                    heard.lock().unwrap().push(line.to_owned());
                })),
            ),
        ])
        .await
        .expect("the runtime starts");
        let model = Arc::new(Scripted {
            replies: Mutex::new(replies.into()),
            calls: AtomicUsize::new(0),
        });
        runtime
            .get::<ModelRegistry>()
            .register(ROUTE, Arc::clone(&model) as Arc<dyn Model>)
            .unwrap();
        let tools = runtime.get::<ToolRegistry>();
        let app_runs = Arc::new(AtomicUsize::new(0));
        let _ = tools
            .register(Arc::new(AppTool(Arc::clone(&app_runs))))
            .unwrap();
        let _ = tools
            .register(Arc::new(Replay(Arc::downgrade(&tools))))
            .unwrap();
        let questions = runtime.get::<UserQuestions>();
        for name in ["work", "ask_then_work"] {
            let _ = tools
                .register(Arc::new(Work {
                    name,
                    questions: Arc::downgrade(&questions),
                }))
                .unwrap();
        }
        // The person answers through a chain registered after the policy
        // started, as a browser's or the terminal's is.
        let _ = questions.answerer(None, Arc::new(Slow(5000)));
        Self {
            model,
            store: runtime.get::<SessionStore>(),
            agents: runtime.get::<dyn Agents>(),
            policy: runtime.get::<RunPolicy>(),
            app_runs,
            lines,
            app_side,
            _runtime: runtime,
        }
    }

    /// The agent of chat `id`, owned by the application when `owned`.
    async fn agent(&self, id: &str, owned: bool, identity: &KarakaIdentity) -> Arc<dyn Agent> {
        let id = SessionId::new(id);
        if owned {
            identity.reserve(&id, &owner()).await.unwrap();
            let session = self.store.open_or_create(id.clone());
            identity.bind(&session, &owner()).await.unwrap();
        }
        self.agents.open(id).unwrap()
    }

    async fn say(&self, agent: &Arc<dyn Agent>, text: &str) {
        agent
            .followup(UserMessage::text(
                format!("user-{text}"),
                UserSource::user(),
                text,
            ))
            .unwrap();
        agent.when_idle().await;
    }

    fn events(&self, id: &str) -> Vec<Entry> {
        self.store.events(&SessionId::new(id)).unwrap()
    }

    fn results(&self, id: &str) -> Vec<String> {
        self.events(id)
            .iter()
            .filter(|entry| entry.event.event_type() == "tool/result")
            .map(|entry| {
                let row = serde_json::to_value(entry).unwrap();
                row.pointer("/data/message/content/0/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    fn endings(&self, id: &str) -> Vec<TurnEndReason> {
        self.events(id)
            .into_iter()
            .filter_map(|entry| match entry.event {
                SessionEvent::TurnEnd(end) => Some(end.reason),
                _ => None,
            })
            .collect()
    }
}

const UNREACHABLE: &str = "http://127.0.0.1:1/usage";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_guard_lets_a_recorded_call_run_once() {
    let h = Harness::new(
        config(UNREACHABLE),
        vec![
            calls(&[("c1", "app_tool", json!({}))]),
            text("ok"),
            calls(&[
                ("dup", "app_tool", json!({})),
                ("dup", "app_tool", json!({})),
            ]),
            text("ok"),
            calls(&[("r1", "replay", json!({}))]),
            text("ok"),
            // An unowned chat is left alone.
            calls(&[
                ("dup", "app_tool", json!({})),
                ("dup", "app_tool", json!({})),
            ]),
            text("ok"),
        ],
    )
    .await;
    let identity = h._runtime.get::<KarakaIdentity>();
    let agent = h.agent("chat", true, &identity).await;
    h.say(&agent, "one").await;
    assert_eq!(h.results("chat"), ["done"]);
    h.say(&agent, "two").await;
    // The loop logs each call as it starts, so the first of two calls
    // sharing an id runs, and the second, recorded twice, is refused.
    let ambiguous = "Error: This tool invocation has already ended or is ambiguous.";
    assert_eq!(h.results("chat")[1..], ["done", ambiguous]);
    h.say(&agent, "three").await;
    assert_eq!(
        h.results("chat")[3],
        "again: Error: This tool invocation was already dispatched."
    );
    assert_eq!(h.app_runs.load(Ordering::SeqCst), 2);

    let loose = h.agent("loose", false, &identity).await;
    h.say(&loose, "four").await;
    assert_eq!(h.results("loose"), ["done", "done"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_past_max_steps_is_rejected() {
    let h = Harness::new(
        RunPolicyConfig {
            max_steps: 1,
            ..config(UNREACHABLE)
        },
        vec![calls(&[("c1", "app_tool", json!({}))]), text("never asked")],
    )
    .await;
    let identity = h._runtime.get::<KarakaIdentity>();
    let agent = h.agent("chat", true, &identity).await;
    h.say(&agent, "go").await;
    assert_eq!(h.endings("chat"), [TurnEndReason::Blocked]);
    assert_eq!(h.model.calls.load(Ordering::SeqCst), 1);
    let steps = h
        .events("chat")
        .iter()
        .filter(|entry| entry.event.event_type() == "step/start")
        .count();
    assert_eq!(steps, 1);
}

#[tokio::test(start_paused = true)]
async fn the_time_budget_cancels_a_turn_but_not_while_a_person_answers() {
    let h = Harness::new(
        config(UNREACHABLE),
        vec![
            // Work past the budget: cancelled.
            calls(&[("w1", "work", json!({ "ms": 2000 }))]),
            // A five-second answer, then 800 ms of work: within it.
            calls(&[("w2", "ask_then_work", json!({ "ms": 800 }))]),
            text("finished"),
            // The answer again, then 1200 ms: over it.
            calls(&[("w3", "ask_then_work", json!({ "ms": 1200 }))]),
        ],
    )
    .await;
    let identity = h._runtime.get::<KarakaIdentity>();
    let agent = h.agent("chat", true, &identity).await;
    let limit = TurnEndReason::Aborted(CancelCause::Hook {
        reason: TIME_LIMIT.into(),
    });
    h.say(&agent, "first").await;
    assert_eq!(h.endings("chat"), std::slice::from_ref(&limit));
    h.say(&agent, "second").await;
    assert_eq!(h.endings("chat")[1], TurnEndReason::Completed);
    h.say(&agent, "third").await;
    assert_eq!(h.endings("chat")[2], limit);
    // An unowned chat has no budget.
    let unbounded = Harness::new(
        config(UNREACHABLE),
        vec![calls(&[("w", "work", json!({ "ms": 2000 }))]), text("done")],
    )
    .await;
    let identity = unbounded._runtime.get::<KarakaIdentity>();
    let loose = unbounded.agent("loose", false, &identity).await;
    unbounded.say(&loose, "go").await;
    assert_eq!(unbounded.endings("loose"), [TurnEndReason::Completed]);
}

/// A loopback usage endpoint answering 500 until `open` is set, then 200,
/// and keeping every request it got.
async fn endpoint(open: Arc<std::sync::atomic::AtomicBool>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/usage", listener.local_addr().unwrap());
    let got: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&got);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let n = socket.read(&mut buffer).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(str::to_owned)
                        })
                        .and_then(|n| n.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).to_string());
            let status = if open.load(Ordering::SeqCst) {
                200
            } else {
                500
            };
            let reason = if status == 200 {
                "OK"
            } else {
                "Internal Server Error"
            };
            let _ = socket
                .write_all(
                    format!("HTTP/1.1 {status} {reason}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await;
        }
    });
    (url, got)
}

async fn until(what: impl Fn() -> bool) {
    for _ in 0..200 {
        if what() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_is_delivered_retried_after_a_500_and_never_twice() {
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (url, got) = endpoint(Arc::clone(&open)).await;
    let h = Harness::new(config(&url), vec![text("first"), text("second")]).await;
    let identity = h._runtime.get::<KarakaIdentity>();
    let agent = h.agent("chat", true, &identity).await;
    h.say(&agent, "one").await;
    // Beside the step and at the turn's end, the endpoint refuses, and the
    // record waits.
    until(|| !got.lock().unwrap().is_empty() && h.policy.pending_usage() == 1).await;
    until(|| {
        h.lines.lock().unwrap().iter().any(|line| {
            line == "Application usage checkpoint failed."
                || line == "Application usage delivery will retry."
        })
    })
    .await;
    let refused = got.lock().unwrap().len();
    // The retry delivers it once the endpoint takes it.
    open.store(true, Ordering::SeqCst);
    until(|| h.policy.pending_usage() == 0).await;
    let expected = |events: &[Entry], nth: usize| {
        let assistant: Vec<Value> = events
            .iter()
            .filter(|entry| entry.event.event_type() == "assistant/message")
            .map(|entry| serde_json::to_value(entry).unwrap())
            .collect();
        let row = &assistant[nth];
        format!(
            r#"{{"applicationId":"app","tenantId":"t1","userId":"u1","chatId":"chat","eventSequence":{},"sourceKind":"assistant","turn":{},"step":1,"usage":{}}}"#,
            row["seq"], row["data"]["turn"], row["data"]["usage"]
        )
    };
    let requests = got.lock().unwrap().clone();
    assert_eq!(requests.len(), refused + 1);
    for request in &requests {
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /usage HTTP/1.1\r\n"), "{head}");
        let head = head.to_ascii_lowercase();
        assert!(
            head.contains("\r\ncontent-type: application/json\r\n"),
            "{head}"
        );
        // Each attempt, the refused ones too, a fresh `usage` token the
        // application takes once.
        let token = request
            .split("\r\n")
            .find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("authorization")
                    .then_some(value)?
                    .strip_prefix("Bearer ")
            })
            .unwrap_or_else(|| panic!("{head}"));
        h.app_side
            .verify(token, Purpose::Usage, now())
            .unwrap_or_else(|refusal| panic!("{refusal}"));
        assert_eq!(body, expected(&h.events("chat"), 0));
    }

    // Flushes after delivery send nothing again.
    for _ in 0..2 {
        h.store.flush(&SessionId::new("chat")).await.unwrap();
    }
    assert_eq!(got.lock().unwrap().len(), refused + 1);

    // The next turn sends only its own, once.
    h.say(&agent, "two").await;
    until(|| got.lock().unwrap().len() == refused + 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let requests = got.lock().unwrap().clone();
    assert_eq!(requests.len(), refused + 2);
    assert_eq!(
        requests[refused + 1].split_once("\r\n\r\n").unwrap().1,
        expected(&h.events("chat"), 1)
    );
    // Usage is accounting: no content goes out.
    assert!(!requests.concat().contains("first"));
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
