//! [`ToolResultPrunerPlugin`].

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_token_meter::TokenMeter;

use crate::{ResolvedConfig, ToolResultPruner};

/// Provides [`ToolResultPruner`], which compaction-basic runs before it
/// summarizes. (dsh: the `tool-result-pruner` row, `ctx.toolResultPruner`.)
#[derive(Debug, Default)]
pub struct ToolResultPrunerPlugin {
    config: ResolvedConfig,
}

impl ToolResultPrunerPlugin {
    /// The plugin with checked budgets ([`resolve_config`](crate::resolve_config)).
    pub fn new(config: ResolvedConfig) -> Self {
        Self { config }
    }
}

impl Plugin for ToolResultPrunerPlugin {
    fn name(&self) -> &str {
        "tool-result-pruner"
    }

    fn requires(&self) -> Vec<PortId> {
        vec![PortId::of::<TokenMeter>()]
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<ToolResultPruner>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        ctx.provide(Arc::new(ToolResultPruner::new(
            self.config,
            ctx.get::<TokenMeter>(),
        )));
        Ok(())
    }
}
