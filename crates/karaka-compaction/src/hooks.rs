//! The `compaction/summary-error` waterfall: what may recover a summary
//! request that failed, by changing its selected input durably first.
//! (dsh: the `compaction/summary-error` event in `compaction/src/index.ts`.)
//!
//! An engine runs the chain when its summarizer fails. Each listener gets
//! the failure and a [`SummaryErrorNext`]; it returns `true` only once it
//! has recorded a durable change to the input, such as offloading an image,
//! after which the engine selects and prices the input again and retries.
//! A listener that can't help hands on with `next.run()`; the end of the
//! chain answers `false`. Listeners run in the order they were added, the
//! first outermost. dsh runs this one on the compaction context, not
//! scoped to an agent, so every listener is global. It is synchronous, as
//! dsh's is.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use karaka_agent::Cancellation;
use karaka_session::{Seq, SessionId};

/// A summary request that failed. (dsh: the waterfall's payload.)
pub struct SummaryError<'a> {
    /// The session whose input was selected.
    pub session: &'a SessionId,
    /// The selected message events, in request order.
    pub source_event_seqs: &'a [Seq],
    /// What the summarizer failed with.
    pub error: &'a (dyn std::error::Error + Send + Sync),
    pub cancel: Option<&'a Cancellation>,
}

/// One listener. (dsh: a `compaction/summary-error` listener.)
pub trait SummaryErrorListener: Send + Sync {
    /// Whether it recovered `failure`, or the rest of the chain's answer.
    fn recover(&self, failure: &SummaryError<'_>, next: SummaryErrorNext<'_>) -> bool;
}

/// The rest of a chain, after the listener it was given to.
pub struct SummaryErrorNext<'a> {
    rest: &'a [Arc<dyn SummaryErrorListener>],
    failure: &'a SummaryError<'a>,
}

impl SummaryErrorNext<'_> {
    /// The rest of the chain's answer; `false` once it is empty.
    pub fn run(self) -> bool {
        match self.rest.split_first() {
            Some((first, rest)) => first.recover(
                self.failure,
                SummaryErrorNext {
                    rest,
                    failure: self.failure,
                },
            ),
            None => false,
        }
    }
}

/// A listener in the hooks, which [`remove`](Self::remove) takes out.
/// Dropping it leaves the listener in.
#[must_use = "dropping a registration keeps the listener; call `remove` to take it out"]
pub struct SummaryErrorRegistration {
    listeners: Weak<Mutex<Listeners>>,
    id: u64,
}

impl SummaryErrorRegistration {
    pub fn remove(self) {
        if let Some(listeners) = self.listeners.upgrade() {
            lock(&listeners).list.retain(|(id, _)| *id != self.id);
        }
    }
}

impl fmt::Debug for SummaryErrorRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SummaryErrorRegistration")
            .field("id", &self.id)
            .finish()
    }
}

#[derive(Default)]
struct Listeners {
    next: u64,
    list: Vec<(u64, Arc<dyn SummaryErrorListener>)>,
}

/// The port the listeners are registered in, and an engine runs.
#[derive(Default)]
pub struct SummaryErrorHooks {
    listeners: Arc<Mutex<Listeners>>,
}

fn lock(listeners: &Mutex<Listeners>) -> MutexGuard<'_, Listeners> {
    listeners.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SummaryErrorHooks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `listener` at the end of the chain.
    pub fn listen(&self, listener: Arc<dyn SummaryErrorListener>) -> SummaryErrorRegistration {
        let mut listeners = lock(&self.listeners);
        listeners.next += 1;
        let id = listeners.next;
        listeners.list.push((id, listener));
        SummaryErrorRegistration {
            listeners: Arc::downgrade(&self.listeners),
            id,
        }
    }

    /// Whether a listener recovered `failure`. (dsh: `ctx.waterfall(
    /// 'compaction/summary-error', payload, () => false)`.)
    pub fn recover(&self, failure: &SummaryError<'_>) -> bool {
        let chain: Vec<Arc<dyn SummaryErrorListener>> = lock(&self.listeners)
            .list
            .iter()
            .map(|(_, listener)| Arc::clone(listener))
            .collect();
        SummaryErrorNext {
            rest: &chain,
            failure,
        }
        .run()
    }
}

impl fmt::Debug for SummaryErrorHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SummaryErrorHooks")
            .field("listeners", &lock(&self.listeners).list.len())
            .finish()
    }
}
