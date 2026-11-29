//! [`CompactionHooksPlugin`].

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

use crate::SummaryErrorHooks;

/// Provides [`SummaryErrorHooks`], empty, for listeners to register in and
/// an engine to run. (dsh: the `compaction/summary-error` event, which any
/// plugin may listen to.)
#[derive(Debug, Default)]
pub struct CompactionHooksPlugin;

impl Plugin for CompactionHooksPlugin {
    fn name(&self) -> &str {
        "compaction-hooks"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<SummaryErrorHooks>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        ctx.provide(Arc::new(SummaryErrorHooks::new()));
        Ok(())
    }
}
