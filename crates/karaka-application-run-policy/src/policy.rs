//! [`RunPolicy`]: the plugin's hooks, over Karaka's ports. (Play This
//! Life: `index.mjs`, `apply`.)
//!
//! | The plugin | Here |
//! | --- | --- |
//! | `ctx.tools.guard` | a global [`ToolGuard`] |
//! | `agent/pre-step` | a global [`PreStepListener`] |
//! | `session/event` (turn/start, turn/end) | a [`SessionListener`]'s `event` |
//! | `session/flush` | the same listener's `flush` |
//! | `approval/request`, `user-questions/request` with `prepend: true` | front answerers (`answerer_first`) |
//! | `session/disposed` | nothing: sessions are never disposed |
//! | the effect's disposer | nothing: plugins never unload |
//! | `setInterval` (5 s) with `unref` | a task, which never holds the process |

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use karaka_agent::{Agents, PreStep, PreStepDecision, PreStepFuture, PreStepListener, PreStepNext};
use karaka_identity::KarakaIdentity;
use karaka_server_auth::ServiceCredentials;
use karaka_session::{
    Appended, CancelCause, Entry, FlushFuture, SessionEvent, SessionHeader, SessionId,
    SessionListener, SessionStore,
};
use karaka_tools::{ToolExecution, ToolGuard};
use karaka_user_approval::{ApprovalAnswerer, ApprovalFuture, ApprovalNext, ApprovalRequest};
use karaka_user_questions::{AnswerFuture, AnswerNext, QuestionAnswerer, QuestionRequest};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::decision::{
    DECISION_TYPES, Decision, USAGE_TYPES, events_json, tool_decision, usage_records,
};
use crate::outbox::Outbox;
use crate::{Log, RunPolicyConfig};

/// How a turn that ran out of time ends. (The plugin's cancel reason.)
pub const TIME_LIMIT: &str = "Application run time limit reached.";

/// How often waiting usage is retried. (The plugin's `setInterval`.)
pub const RETRY: Duration = Duration::from_secs(5);

/// One turn's time budget.
struct Budget {
    /// Which budget this is, so a waiter on an earlier turn's leaves this
    /// one alone.
    id: u64,
    remaining: Duration,
    started_at: Instant,
    /// Questions and approvals waiting for a person; the clock stops while
    /// there are any.
    waiters: u32,
    timer: Option<JoinHandle<()>>,
}

/// The policy, shared by its hooks.
pub struct RunPolicy {
    config: RunPolicyConfig,
    store: Arc<SessionStore>,
    identity: Arc<KarakaIdentity>,
    agents: Arc<dyn Agents>,
    outbox: Outbox,
    /// Each session's last event sequence handed to the outbox.
    delivered: Mutex<HashMap<SessionId, i64>>,
    /// One delivery per session at a time.
    sending: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    budgets: Mutex<HashMap<SessionId, Budget>>,
    /// Each session's `turn:callId` keys already let through.
    dispatched: Mutex<HashMap<SessionId, HashSet<String>>>,
    budget_ids: AtomicU64,
    runtime: Handle,
    log: Log,
    me: Weak<RunPolicy>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every change is finished before anything that could panic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RunPolicy {
    /// The policy, with its outbox posting to `config.usage_url` with
    /// tokens from `credentials`.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime, which runs its timers.
    pub(crate) fn new(
        config: RunPolicyConfig,
        store: Arc<SessionStore>,
        identity: Arc<KarakaIdentity>,
        agents: Arc<dyn Agents>,
        credentials: Arc<dyn ServiceCredentials>,
        log: Log,
    ) -> Result<Arc<Self>, String> {
        let outbox = Outbox::new(
            config.usage_url.clone(),
            config.application_id.clone(),
            credentials,
        )?;
        Ok(Arc::new_cyclic(|me| Self {
            config,
            store,
            identity,
            agents,
            outbox,
            delivered: Mutex::default(),
            sending: Mutex::default(),
            budgets: Mutex::default(),
            dispatched: Mutex::default(),
            budget_ids: AtomicU64::new(0),
            runtime: Handle::current(),
            log,
            me: me.clone(),
        }))
    }

    /// Whether the configured application owns the session, by the owner
    /// known now. (The plugin: `owns`.)
    fn owns(&self, header: &SessionHeader) -> bool {
        matches!(
            self.identity.owner_of_cached_header(header),
            Ok(Some(owner)) if owner.application_id.as_str() == self.config.application_id
        )
    }

    /// Starts retrying waiting usage every [`RETRY`].
    pub(crate) fn start_retry(&self) {
        let me = self.me.clone();
        self.runtime.spawn(async move {
            let mut every = tokio::time::interval_at(Instant::now() + RETRY, RETRY);
            loop {
                every.tick().await;
                let Some(policy) = me.upgrade() else {
                    return;
                };
                if policy.outbox.flush().await.is_err() {
                    (policy.log)("Application usage delivery will retry.");
                }
            }
        });
    }

    /// Posts waiting usage now. (The plugin: `outbox.flush()`.)
    ///
    /// # Errors
    ///
    /// As the outbox's flush.
    pub async fn flush_usage(&self) -> Result<(), String> {
        self.outbox.flush().await
    }

    /// How many usage records wait.
    pub fn pending_usage(&self) -> usize {
        self.outbox.len()
    }

    /// Hands the session's new usage to the outbox, then flushes it.
    /// (The plugin: `deliver`.)
    ///
    /// # Errors
    ///
    /// The owner can't be resolved, or the flush failed; the records stay
    /// in the outbox.
    pub async fn deliver(&self, id: &SessionId) -> Result<(), String> {
        let Some(session) = self.store.get(id) else {
            return Ok(());
        };
        if !self.owns(session.header()) {
            return Ok(());
        }
        let turn = Arc::clone(lock(&self.sending).entry(id.clone()).or_default());
        let _one_at_a_time = turn.lock().await;
        let owner = self
            .identity
            .owner_of_session(&session)
            .await
            .map_err(|error| error.to_string())?;
        let after = lock(&self.delivered).get(id).copied().unwrap_or(-1);
        let events = events_json(&session.events(), &USAGE_TYPES);
        for record in usage_records(&events, id.as_str(), owner.as_ref(), after) {
            let seq = record
                .get("eventSequence")
                .and_then(Value::as_i64)
                .unwrap_or(after);
            self.outbox.enqueue(record);
            lock(&self.delivered).insert(id.clone(), seq);
        }
        self.outbox.flush().await
    }

    /// Delivers in the background, saying so if it fails.
    fn deliver_later(&self, id: SessionId, failure: &'static str) {
        let me = self.me.clone();
        self.runtime.spawn(async move {
            if let Some(policy) = me.upgrade()
                && policy.deliver(&id).await.is_err()
            {
                (policy.log)(failure);
            }
        });
    }

    /// Starts the clock on `budget`. (The plugin: `arm`.)
    fn arm(&self, id: &SessionId, budget: &mut Budget) {
        budget.started_at = Instant::now();
        let agents = Arc::clone(&self.agents);
        let (id, remaining) = (id.clone(), budget.remaining);
        budget.timer = Some(self.runtime.spawn(async move {
            tokio::time::sleep(remaining).await;
            if let Some(agent) = agents.get(&id) {
                agent.cancel(CancelCause::Hook {
                    reason: TIME_LIMIT.into(),
                });
            }
        }));
    }

    /// Stops and forgets the session's budget. (The plugin: `clearBudget`.)
    fn clear_budget(&self, id: &SessionId) {
        if let Some(budget) = lock(&self.budgets).remove(id)
            && let Some(timer) = budget.timer
        {
            timer.abort();
        }
    }

    fn start_budget(&self, id: &SessionId) {
        self.clear_budget(id);
        let mut budget = Budget {
            id: self.budget_ids.fetch_add(1, Ordering::Relaxed),
            remaining: Duration::from_millis(self.config.max_duration_ms),
            started_at: Instant::now(),
            waiters: 0,
            timer: None,
        };
        self.arm(id, &mut budget);
        lock(&self.budgets).insert(id.clone(), budget);
    }

    /// Stops the clock while a person is asked something, if the session
    /// is owned and its turn has a budget.
    fn hold(&self, id: &SessionId) -> Option<Held> {
        let session = self.store.get(id)?;
        if !self.owns(session.header()) {
            return None;
        }
        let mut budgets = lock(&self.budgets);
        let budget = budgets.get_mut(id)?;
        if budget.waiters == 0 {
            if let Some(timer) = budget.timer.take() {
                timer.abort();
            }
            budget.remaining = budget.remaining.saturating_sub(budget.started_at.elapsed());
        }
        budget.waiters += 1;
        Some(Held {
            policy: self.me.upgrade()?,
            id: id.clone(),
            budget: budget.id,
        })
    }

    /// The guard's check of one call. (The plugin's `tools.guard`.)
    fn check(&self, execution: &ToolExecution) -> Option<String> {
        let agent = execution.agent.as_ref()?;
        let session = self.store.get(agent.id())?;
        match self.identity.owner_of_cached_header(session.header()) {
            Ok(Some(owner)) if owner.application_id.as_str() == self.config.application_id => {}
            Ok(_) => return None,
            Err(error) => return Some(error.to_string()),
        }
        let events = events_json(&session.events(), &DECISION_TYPES);
        if let Decision::Deny(reason) = tool_decision(
            &events,
            &execution.call_id,
            &execution.name,
            &self.config,
            &execution.arguments,
        ) {
            return Some(reason.into());
        }
        let turn = events
            .iter()
            .rev()
            .find(|event| event.get("type").and_then(Value::as_str) == Some("turn/start"))
            .and_then(|event| event.pointer("/data/turn"))
            .map_or_else(|| "undefined".to_owned(), Value::to_string);
        let key = format!("{turn}:{}", execution.call_id);
        let mut dispatched = lock(&self.dispatched);
        if !dispatched
            .entry(session.id().clone())
            .or_default()
            .insert(key)
        {
            return Some("This tool invocation was already dispatched.".into());
        }
        None
    }
}

impl std::fmt::Debug for RunPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunPolicy")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// A person is being asked: when the last question or approval of the
/// turn ends, the clock starts again with what was left. A dropped wait
/// counts as ended.
struct Held {
    policy: Arc<RunPolicy>,
    id: SessionId,
    budget: u64,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut budgets = lock(&self.policy.budgets);
        if let Some(budget) = budgets.get_mut(&self.id)
            && budget.id == self.budget
        {
            budget.waiters -= 1;
            if budget.waiters == 0 {
                self.policy.arm(&self.id, budget);
            }
        }
    }
}

/// The hooks, each holding the policy weakly.
pub(crate) struct Hooks(pub Weak<RunPolicy>);

impl ToolGuard for Hooks {
    fn check(&self, execution: &ToolExecution) -> Option<String> {
        self.0.upgrade()?.check(execution)
    }
}

impl PreStepListener for Hooks {
    /// Rejects a step past `maxSteps`, and delivers usage beside the step:
    /// usage is accounting, not a gate.
    fn decide<'a>(&'a self, step: &'a PreStep, next: PreStepNext<'a>) -> PreStepFuture<'a> {
        Box::pin(async move {
            let Some(policy) = self.0.upgrade() else {
                return next.run().await;
            };
            let id = step.agent.id();
            let Some(session) = policy.store.get(id) else {
                return next.run().await;
            };
            if !policy.owns(session.header()) {
                return next.run().await;
            }
            let steps = session
                .events()
                .iter()
                .filter(|entry| started_in(entry, step.turn))
                .count() as u64;
            if steps >= policy.config.max_steps {
                return Ok(PreStepDecision::Reject);
            }
            policy.deliver_later(id.clone(), "Application usage delivery will retry.");
            next.run().await
        })
    }
}

/// Whether `entry` is a `step/start` of `turn`.
fn started_in(entry: &Entry, turn: u64) -> bool {
    matches!(&entry.event, SessionEvent::StepStart(step) if step.turn == turn)
}

impl SessionListener for Hooks {
    /// A turn's start starts its budget; its end stops it and makes the
    /// turn's usage a checkpoint: flushed, then delivered.
    fn event(&self, session: &Appended<'_>, entry: &Entry) {
        let Some(policy) = self.0.upgrade() else {
            return;
        };
        if !policy.owns(session.header()) {
            return;
        }
        match entry.event {
            SessionEvent::TurnStart(_) => policy.start_budget(session.id()),
            SessionEvent::TurnEnd(_) => {
                policy.clear_budget(session.id());
                // Final usage is delivered at this checkpoint; a runtime
                // started again sends a chat's whole history again.
                let (store, id, log) = (
                    Arc::clone(&policy.store),
                    session.id().clone(),
                    Arc::clone(&policy.log),
                );
                policy.runtime.spawn(async move {
                    if store.flush(&id).await.is_err() {
                        log("Application usage checkpoint failed.");
                    }
                });
            }
            _ => {}
        }
    }

    /// The session's usage, delivered as part of its flush.
    fn flush(&self, id: &SessionId) -> Option<FlushFuture> {
        let policy = self.0.upgrade()?;
        let session = policy.store.get(id)?;
        if !policy.owns(session.header()) {
            return None;
        }
        let id = id.clone();
        Some(Box::pin(async move {
            policy.deliver(&id).await.map_err(Into::into)
        }))
    }
}

impl QuestionAnswerer for Hooks {
    fn answer<'a>(
        &'a self,
        request: &'a QuestionRequest,
        next: AnswerNext<'a>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            let held = match (&request.agent, self.0.upgrade()) {
                (Some(agent), Some(policy)) => policy.hold(agent.id()),
                _ => None,
            };
            let answer = next.run().await;
            drop(held);
            answer
        })
    }
}

impl ApprovalAnswerer for Hooks {
    fn answer<'a>(
        &'a self,
        request: &'a ApprovalRequest,
        next: ApprovalNext<'a>,
    ) -> ApprovalFuture<'a> {
        Box::pin(async move {
            let held = self
                .0
                .upgrade()
                .and_then(|policy| policy.hold(request.agent.id()));
            let outcome = next.run().await;
            drop(held);
            outcome
        })
    }
}
