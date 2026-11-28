//! Tool guards: monotonic checks after the gate. (dsh: `ToolGuard`,
//! `tools.guard()` and `guardReason` in `tools/src/index.ts`.)
//!
//! A guard runs after every `tools/pre-execute` listener, only when the
//! chain, and an `ask`'s approval, allowed the call, and before the tool.
//! It can deny, with a reason, or abstain; it can't allow. So however the
//! chain's listeners are ordered, a guard's denial stands. The first guard
//! that denies wins, and the model reads `Error: <reason>`, as it reads a
//! listener's denial.
//!
//! # Order
//!
//! The global guards first, then each scope's on the caller's chain, the
//! farthest first, each in the order they were added. Within a layer the
//! guards are read live, as dsh iterates its table: a guard added to it by
//! an earlier guard of the same call runs in that call, and one removed
//! before its turn doesn't. When a layer's last guard is removed, dsh
//! starts a fresh table, so guards added to it after that wait for the next
//! call; here each table has a generation that does the same. The scopes
//! are those on the chain when the guards start.

use std::sync::{Arc, PoisonError, RwLock};

use crate::ToolExecution;

/// A monotonic check of a call: `Some(reason)` denies it, `None` leaves it
/// as it is. (dsh: `ToolGuard`.)
///
/// It is synchronous, as dsh's is, and must not register or remove guards
/// while it holds a lock of its own that another guard takes.
pub trait ToolGuard: Send + Sync {
    fn check(&self, execution: &ToolExecution) -> Option<String>;
}

impl<F> ToolGuard for F
where
    F: Fn(&ToolExecution) -> Option<String> + Send + Sync,
{
    fn check(&self, execution: &ToolExecution) -> Option<String> {
        self(execution)
    }
}

/// One layer's guards, and the generation of the table they are in.
#[derive(Default)]
pub(crate) struct Guards {
    pub(crate) list: Vec<(u64, Arc<dyn ToolGuard>)>,
    pub(crate) generation: u64,
}

impl Guards {
    /// Adds `guard` as `id`. A first guard starts a new table, `generation`.
    pub(crate) fn add(&mut self, id: u64, generation: u64, guard: Arc<dyn ToolGuard>) {
        if self.list.is_empty() {
            self.generation = generation;
        }
        self.list.push((id, guard));
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.list.retain(|(known, _)| *known != id);
    }

    /// The next guard after `after`, if the table is still `generation`.
    fn next(&self, generation: u64, after: u64) -> Option<(u64, Arc<dyn ToolGuard>)> {
        if self.generation != generation {
            return None;
        }
        self.list
            .iter()
            .find(|(id, _)| *id > after)
            .map(|(id, guard)| (*id, Arc::clone(guard)))
    }
}

/// The first denial of one layer's guards, read live. `guards` gives the
/// layer's guards when it still exists; the lock it takes is let go before
/// each guard runs, so a guard may change the guards.
pub(crate) fn layer_reason<L>(
    lock: &RwLock<L>,
    guards: impl Fn(&L) -> Option<&Guards>,
    execution: &ToolExecution,
) -> Option<String> {
    let read = || lock.read().unwrap_or_else(PoisonError::into_inner);
    let generation = {
        let layers = read();
        let found = guards(&layers)?;
        if found.list.is_empty() {
            return None;
        }
        found.generation
    };
    let mut after = 0;
    loop {
        let (id, guard) = {
            let layers = read();
            guards(&layers)?.next(generation, after)?
        };
        after = id;
        if let Some(reason) = guard.check(execution) {
            return Some(reason);
        }
    }
}
