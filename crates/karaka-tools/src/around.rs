//! The `tools/execute` waterfall: listeners around a call's dispatch, for
//! timeouts, retries or metrics, and for a result a listener rewrites.
//! (dsh: `tools/execute` in `tools/src/index.ts`, its declaration at
//! line 155 and `dispatchScheduledExecution`.)
//!
//! It runs once the gate and the guards let a call through. Each listener
//! gets the call and an [`ExecuteNext`], and resolves to the result: by
//! running the rest of the chain and returning what it gives, changed or
//! not, or without running it, which skips the tool. The end of the chain
//! is the dispatch itself: the lookup of the tool, the check of its
//! arguments, and its run, so a listener sees an unknown tool's or bad
//! arguments' error result as dsh's sees its normalized failure.
//!
//! dsh's listeners may change only `exec.signal`; a Karaka call has no
//! signal, so here a listener gets the call to read. A listener that fails
//! fails the call, `Error: <message>`. Listeners are global, or filed under
//! a scope and run for the calls of the agents whose chain holds it, in the
//! order they were added, whatever their scopes, the first outermost, as
//! dsh's scope-filtered waterfall runs them.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use karaka_scope::{ScopeChain, ScopeKey};

use crate::{ToolExecution, ToolFuture, ToolOutput};

/// Why a listener failed.
pub type ExecuteError = Box<dyn std::error::Error + Send + Sync>;

/// What a listener, and the rest of a chain, resolve to.
pub type ExecuteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolOutput, ExecuteError>> + Send + 'a>>;

/// One listener around dispatch. (dsh: a `tools/execute` listener.)
pub trait ExecuteListener: Send + Sync {
    /// Resolves `call`'s result, usually by running `next` and passing on,
    /// or changing, what it gives.
    fn around<'a>(&'a self, call: &'a ToolExecution, next: ExecuteNext<'a>) -> ExecuteFuture<'a>;
}

/// The dispatch at the end of a chain.
pub(crate) type Dispatch<'a> = &'a (dyn Fn() -> ToolFuture<'a> + Send + Sync);

/// The rest of a chain, after the listener it was given to.
pub struct ExecuteNext<'a> {
    rest: &'a [Arc<dyn ExecuteListener>],
    call: &'a ToolExecution,
    dispatch: Dispatch<'a>,
}

impl<'a> ExecuteNext<'a> {
    pub(crate) fn new(
        rest: &'a [Arc<dyn ExecuteListener>],
        call: &'a ToolExecution,
        dispatch: Dispatch<'a>,
    ) -> Self {
        Self {
            rest,
            call,
            dispatch,
        }
    }

    /// Runs the rest of the chain, and the dispatch once it is empty.
    pub fn run(self) -> ExecuteFuture<'a> {
        match self.rest.split_first() {
            Some((first, rest)) => first.around(
                self.call,
                ExecuteNext {
                    rest,
                    call: self.call,
                    dispatch: self.dispatch,
                },
            ),
            None => {
                let dispatch = (self.dispatch)();
                Box::pin(async move { Ok(dispatch.await) })
            }
        }
    }
}

/// A listener around dispatch, which [`remove`](Self::remove) takes out.
/// Dropping it leaves the listener in.
#[must_use = "dropping a registration keeps the listener; call `remove` to take it out"]
pub struct ExecuteRegistration {
    listeners: Weak<Mutex<Listeners>>,
    id: u64,
}

impl ExecuteRegistration {
    /// Takes the listener out. (dsh: the listener's disposer.)
    pub fn remove(self) {
        if let Some(listeners) = self.listeners.upgrade() {
            lock(&listeners).list.retain(|(id, _, _)| *id != self.id);
        }
    }
}

impl fmt::Debug for ExecuteRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecuteRegistration")
            .field("id", &self.id)
            .finish()
    }
}

#[derive(Default)]
pub(crate) struct Listeners {
    next: u64,
    list: Vec<(u64, Option<ScopeKey>, Arc<dyn ExecuteListener>)>,
}

/// The listeners around dispatch, shared with each call's future.
#[derive(Default, Clone)]
pub(crate) struct Around(pub(crate) Arc<Mutex<Listeners>>);

impl Around {
    pub(crate) fn listen(
        &self,
        scope: Option<&ScopeKey>,
        listener: Arc<dyn ExecuteListener>,
        first: bool,
    ) -> ExecuteRegistration {
        let mut listeners = lock(&self.0);
        listeners.next += 1;
        let id = listeners.next;
        let entry = (id, scope.cloned(), listener);
        if first {
            listeners.list.insert(0, entry);
        } else {
            listeners.list.push(entry);
        }
        ExecuteRegistration {
            listeners: Arc::downgrade(&self.0),
            id,
        }
    }

    /// The listeners a call from an agent seeing `viewer` runs, now.
    pub(crate) fn chain(&self, viewer: &ScopeChain) -> Vec<Arc<dyn ExecuteListener>> {
        lock(&self.0)
            .list
            .iter()
            .filter(|(_, owner, _)| viewer.admits(owner.as_ref()))
            .map(|(_, _, listener)| Arc::clone(listener))
            .collect()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every change is one push or removal.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
