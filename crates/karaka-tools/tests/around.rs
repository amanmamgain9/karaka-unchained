//! The `tools/execute` waterfall around dispatch. Ported from dsh's
//! `tools/tests/tools.spec.ts`: "a thrown tool is normalized to an isError
//! result BEFORE a tools/execute listener sees next()", "a tools/execute
//! listener can short-circuit dispatch by returning a result without
//! next()", "returns an isError result when a tools/execute listener
//! throws", and the scope filter of `scoped.spec.ts`'s dispatch cases; plus
//! the order of listeners, a replaced result, and a call the guards stop.
//!
//! Not ported: the signal cases (a Karaka call has no signal; a wrapper may
//! only read the call), result freezing and canonical-result revalidation
//! (a listener gets an owned result, and results are text), and
//! `additionalContexts` (not modelled).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use karaka_agent::{Agent, FrameListener, FrameListeners, FrameSubscription, InboxError, WhenIdle};
use karaka_model::{ToolCall, ToolSchema};
use karaka_scope::{ScopeChain, ScopeKey};
use karaka_session::{CancelCause, SessionId, UserMessage};
use karaka_tools::{
    ExecuteFuture, ExecuteListener, ExecuteNext, Tool, ToolExecution, ToolFuture, ToolOutput,
    ToolRegistry, ToolRun,
};
use serde_json::Value;

struct Stub {
    id: SessionId,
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

    fn scope(&self) -> ScopeChain {
        ScopeChain::session(self.id.clone())
    }
}

fn agent(id: &str) -> Arc<dyn Agent> {
    Arc::new(Stub {
        id: SessionId::new(id),
        frames: FrameListeners::new(),
    })
}

/// `echo`, or a tool that fails with `boom`, counting its runs.
struct Echo {
    name: &'static str,
    runs: Arc<AtomicUsize>,
}

impl Tool for Echo {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name.into(),
            description: "echo".into(),
            parameters:
                r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#
                    .into(),
        }
    }

    fn execute<'a>(&'a self, args: Value, _: ToolRun) -> ToolFuture<'a> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if self.name == "boom" {
                return ToolOutput::error("Error: kaboom");
            }
            ToolOutput::ok(format!(
                "echo: {}",
                args["text"].as_str().unwrap_or_default()
            ))
        })
    }
}

fn registry() -> (ToolRegistry, Arc<AtomicUsize>) {
    let registry = ToolRegistry::new();
    let runs = Arc::new(AtomicUsize::new(0));
    for name in ["echo", "boom"] {
        let _ = registry
            .register(Arc::new(Echo {
                name,
                runs: Arc::clone(&runs),
            }))
            .unwrap();
    }
    (registry, runs)
}

async fn run(
    registry: &ToolRegistry,
    name: &str,
    args: &str,
    agent: Option<Arc<dyn Agent>>,
) -> ToolOutput {
    let call = ToolCall {
        id: "c1".into(),
        name: name.into(),
        arguments: args.into(),
    };
    registry.execute(&call, agent).await
}

/// A listener from a closure over the call and the rest of the chain.
struct With<F>(F);

impl<F> ExecuteListener for With<F>
where
    F: for<'a> Fn(&'a ToolExecution, ExecuteNext<'a>) -> ExecuteFuture<'a> + Send + Sync,
{
    fn around<'a>(&'a self, call: &'a ToolExecution, next: ExecuteNext<'a>) -> ExecuteFuture<'a> {
        (self.0)(call, next)
    }
}

fn with<F>(f: F) -> Arc<dyn ExecuteListener>
where
    F: for<'a> Fn(&'a ToolExecution, ExecuteNext<'a>) -> ExecuteFuture<'a> + Send + Sync + 'static,
{
    Arc::new(With(f))
}

#[tokio::test]
async fn a_listener_sees_the_tools_failure_as_a_result() {
    let (registry, _) = registry();
    let seen: Arc<Mutex<Vec<(bool, String)>>> = Arc::default();
    let note = Arc::clone(&seen);
    let _around = registry.on_execute(
        None,
        with(move |_, next| {
            let note = Arc::clone(&note);
            Box::pin(async move {
                let result = next.run().await?;
                note.lock()
                    .unwrap()
                    .push((result.is_error, result.content.clone()));
                Ok(result)
            })
        }),
    );
    let result = run(&registry, "boom", r#"{"text":"x"}"#, None).await;
    assert!(result.is_error);
    assert_eq!(result.content, "Error: kaboom");
    // An unknown tool and bad arguments fail inside the dispatch too, so
    // the listener sees them, as dsh's resolves the tool in the body.
    run(&registry, "nope", "{}", None).await;
    run(&registry, "echo", "{}", None).await;
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], (true, "Error: kaboom".into()));
    assert_eq!(seen[1], (true, "Error: unknown tool \"nope\"".into()));
    assert!(
        seen[2].1.starts_with("Error: invalid arguments: "),
        "{:?}",
        seen[2]
    );
}

#[tokio::test]
async fn a_listener_can_answer_without_dispatching() {
    let (registry, runs) = registry();
    let _around = registry.on_execute(
        None,
        with(|_, _| Box::pin(async { Ok(ToolOutput::ok("short-circuited")) })),
    );
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, None).await;
    assert_eq!(result.content, "short-circuited");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failing_listener_fails_the_call() {
    let (registry, runs) = registry();
    let _around = registry.on_execute(
        None,
        with(|_, _| Box::pin(async { Err("wrapper broke".into()) })),
    );
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, None).await;
    assert!(result.is_error);
    assert_eq!(result.content, "Error: wrapper broke");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn listeners_nest_in_the_order_added_and_may_replace_the_result() {
    let (registry, _) = registry();
    let order: Arc<Mutex<Vec<String>>> = Arc::default();
    let layer = |label: &'static str| {
        let order = Arc::clone(&order);
        with(move |call, next| {
            let order = Arc::clone(&order);
            Box::pin(async move {
                order
                    .lock()
                    .unwrap()
                    .push(format!("{label} in {}", call.name));
                let mut result = next.run().await?;
                order.lock().unwrap().push(format!("{label} out"));
                result.content = format!("{label}({})", result.content);
                Ok(result)
            })
        })
    };
    let outer = registry.on_execute(None, layer("outer"));
    let _inner = registry.on_execute(
        Some(&ScopeKey::Session(SessionId::new("a"))),
        layer("inner"),
    );
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, Some(agent("a"))).await;
    assert_eq!(result.content, "outer(inner(echo: hi))");
    assert_eq!(
        *order.lock().unwrap(),
        ["outer in echo", "inner in echo", "inner out", "outer out"]
    );
    // Another agent's call doesn't run the scoped listener.
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, Some(agent("b"))).await;
    assert_eq!(result.content, "outer(echo: hi)");
    // Removed, a listener is out of the chain.
    outer.remove();
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, Some(agent("b"))).await;
    assert_eq!(result.content, "echo: hi");
}

// dsh's `prepend: true`: a listener added first wraps those already
// there, and on the gate it decides first.
#[tokio::test]
async fn a_prepended_listener_runs_outermost() {
    let (registry, _) = registry();
    let layer = |label: &'static str| {
        with(move |_, next| {
            Box::pin(async move {
                let mut result = next.run().await?;
                result.content = format!("{label}({})", result.content);
                Ok(result)
            })
        })
    };
    let _later = registry.on_execute(None, layer("later"));
    let _first = registry.on_execute_first(None, layer("first"));
    let result = run(&registry, "echo", r#"{"text":"hi"}"#, Some(agent("a"))).await;
    assert_eq!(result.content, "first(later(echo: hi))");
}

#[tokio::test]
async fn a_call_the_guards_stop_never_reaches_the_listeners() {
    let (registry, _) = registry();
    let reached = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reached);
    let _around = registry.on_execute(
        None,
        with(move |_, next| {
            count.fetch_add(1, Ordering::SeqCst);
            next.run()
        }),
    );
    let _guard = registry.guard(None, Arc::new(|_: &ToolExecution| Some("no".to_owned())));
    assert_eq!(
        run(&registry, "echo", r#"{"text":"hi"}"#, None)
            .await
            .content,
        "Error: no"
    );
    assert_eq!(reached.load(Ordering::SeqCst), 0);
}
