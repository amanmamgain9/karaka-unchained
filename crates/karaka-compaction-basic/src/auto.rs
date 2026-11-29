//! Compacting on its own: between steps for pressure, and on a context
//! overflow to retry the request. (dsh: `_registerAutomaticCompaction`,
//! `compaction-basic/src/index.ts:148-235`.)
//!
//! - Before each step, the engine compacts if the latest request's
//!   pressure reached the threshold, then the step goes on whatever
//!   happened. A failure is warned about; a policy that can't fit a
//!   target's window is warned about once per target.
//! - When a request fails with the provider's context overflow, the engine
//!   forces one reduction and asks for a retry, if the surface actually
//!   changed, up to `maxOverflowRetries` times. The count starts again when
//!   an answer lands (`assistant/message`) and when the agent goes idle.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use karaka_agent::{
    Agent, HookFuture, Next, PreStep, PreStepFuture, PreStepListener, PreStepNext, RequestError,
    RequestErrorAction, RequestErrorHandler,
};
use karaka_compaction::{CompactionResult, CompactionTrigger};
use karaka_session::{Appended, Entry, FlushFuture, SessionId, SessionListener};

use crate::config::{Target, resolve_target_policy};
use crate::engine::{BasicCompactionEngine, EngineError};

/// dsh's code for a request too large for the model's window
/// (`CONTEXT_WINDOW_EXCEEDED_CODE`).
const CONTEXT_WINDOW_EXCEEDED: &str = "CONTEXT_WINDOW_EXCEEDED";

/// How loud a line is. (dsh: the logger's `info` and `warn`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
}

/// Where the plugin's lines go: dsh's `ctx.logger`.
pub type Log = Arc<dyn Fn(Level, &str) + Send + Sync>;

/// One line for a compaction that landed. (`logResult`, `index.ts:150-156`.)
fn landed(result: &CompactionResult, trigger: &str) -> String {
    format!(
        "compaction ({trigger}): shadowed {} surface nodes (seqs {}-{}, ~{} tokens)",
        result.shadowed_seqs.len(),
        result.shadowed_range.start,
        result.shadowed_range.end,
        result.shadowed_token_count
    )
}

/// Compacts for pressure before each step. (dsh: the `agent/pre-step`
/// listener, `index.ts:158-176`.)
pub(crate) struct PressureListener {
    pub(crate) engine: Arc<BasicCompactionEngine>,
    pub(crate) log: Log,
    /// The targets already warned about, by `provider/model`.
    warned: Mutex<HashSet<String>>,
}

impl PressureListener {
    pub(crate) fn new(engine: Arc<BasicCompactionEngine>, log: Log) -> Self {
        Self {
            engine,
            log,
            warned: Mutex::new(HashSet::new()),
        }
    }
}

impl PreStepListener for PressureListener {
    fn decide<'a>(&'a self, step: &'a PreStep, next: PreStepNext<'a>) -> PreStepFuture<'a> {
        Box::pin(async move {
            if !step.cancel.is_cancelled() {
                match self
                    .engine
                    .compact_for(&step.agent, CompactionTrigger::Pressure, &step.cancel)
                    .await
                {
                    Ok(Some(result)) => (self.log)(Level::Info, &landed(&result, "step pressure")),
                    Ok(None) => {}
                    Err(error) => {
                        let repeated = match &error {
                            EngineError::TargetPressure(error) => !self
                                .warned
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(error.target_key.clone()),
                            EngineError::Compaction(_) => false,
                        };
                        if !repeated {
                            (self.log)(
                                Level::Warn,
                                &format!("step compaction failed: {error}; continuing the turn"),
                            );
                        }
                    }
                }
            }
            next.run().await
        })
    }
}

/// Each agent's overflow retries since its last answer or idle, by
/// `Agent::instance`, with its session.
type Counts = Arc<Mutex<HashMap<usize, (SessionId, u64)>>>;

/// Recovers a request that overflowed the window. (dsh: the
/// `agent/request-error` listener, `index.ts:190-234`.)
pub(crate) struct OverflowHandler {
    engine: Arc<BasicCompactionEngine>,
    log: Log,
    counts: Counts,
}

impl OverflowHandler {
    pub(crate) fn new(engine: Arc<BasicCompactionEngine>, log: Log) -> Self {
        Self {
            engine,
            log,
            counts: Arc::default(),
        }
    }

    /// The listener that starts the counts again when an answer lands.
    pub(crate) fn reset(&self) -> OverflowReset {
        OverflowReset(Arc::clone(&self.counts))
    }

    fn retries(&self, agent: &Arc<dyn Agent>) -> u64 {
        lock(&self.counts)
            .get(&agent.instance())
            .map_or(0, |(_, retries)| *retries)
    }

    /// Counts one more retry for `agent`. The first since a reset also
    /// waits for the agent to go idle, to start the count again then.
    /// (dsh: the `agent/status` listener, `index.ts:178-180`.)
    fn count(&self, agent: &Arc<dyn Agent>, session: &SessionId) {
        let instance = agent.instance();
        let first = {
            let mut counts = lock(&self.counts);
            let entry = counts
                .entry(instance)
                .or_insert_with(|| (session.clone(), 0));
            entry.1 += 1;
            entry.1 == 1
        };
        if first {
            let counts = Arc::clone(&self.counts);
            let agent = Arc::clone(agent);
            tokio::spawn(async move {
                agent.when_idle().await;
                lock(&counts).remove(&instance);
            });
        }
    }
}

fn lock(counts: &Counts) -> std::sync::MutexGuard<'_, HashMap<usize, (SessionId, u64)>> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RequestErrorHandler for OverflowHandler {
    fn handle<'a>(&'a self, error: &'a RequestError, next: Next<'a>) -> HookFuture<'a> {
        Box::pin(async move {
            if error.failure.code != CONTEXT_WINDOW_EXCEEDED || error.cancel.is_cancelled() {
                return next.run().await;
            }
            let agent = &error.agent;
            let target = error.session.request_header().and(
                agent
                    .request_target()
                    .filter(|target| !target.provider.is_empty() && !target.model.is_empty()),
            );
            let Some(target) = target else {
                return next.run().await;
            };
            let policy = resolve_target_policy(
                self.engine.config(),
                &Target::new(target.provider, target.model),
            );
            let retries = self.retries(agent);
            if retries >= policy.max_overflow_retries {
                return next.run().await;
            }

            let generation = error.session.surface_generation();
            match self
                .engine
                .compact_for(agent, CompactionTrigger::ContextOverflow, &error.cancel)
                .await
            {
                Err(failure) => {
                    let cancelled = error.cancel.is_cancelled();
                    // A durable reduction that landed before a later failure
                    // is reason enough to retry; a cancel still wins.
                    if !cancelled && error.session.surface_generation() > generation {
                        (self.log)(
                            Level::Warn,
                            &format!(
                                "context-overflow compaction failed after durable surface progress: {failure}; retrying from the replacement surface"
                            ),
                        );
                        self.count(agent, error.session.id());
                        return Ok(Some(RequestErrorAction::Retry));
                    }
                    (self.log)(
                        Level::Warn,
                        &format!(
                            "context-overflow compaction failed: {failure}; {}",
                            if cancelled {
                                "cancellation prevents retry"
                            } else {
                                "preserving the original request error"
                            }
                        ),
                    );
                    next.run().await
                }
                Ok(result) => {
                    if error.cancel.is_cancelled()
                        || error.session.surface_generation() <= generation
                    {
                        return next.run().await;
                    }
                    if let Some(result) = &result {
                        (self.log)(Level::Info, &landed(result, "context overflow recovery"));
                    }
                    self.count(agent, error.session.id());
                    Ok(Some(RequestErrorAction::Retry))
                }
            }
        })
    }
}

/// Starts a session's overflow counts again when an answer lands: a
/// successful response begins a fresh recovery sequence, even when tool
/// calls carry the turn into another request. (dsh: the `session/event`
/// listener, `index.ts:182-188`.)
pub(crate) struct OverflowReset(Counts);

impl SessionListener for OverflowReset {
    fn event(&self, session: &Appended<'_>, entry: &Entry) {
        if entry.event.event_type() == "assistant/message" {
            lock(&self.0).retain(|_, (owner, _)| owner != session.id());
        }
    }

    fn flush(&self, _: &SessionId) -> Option<FlushFuture> {
        None
    }
}
