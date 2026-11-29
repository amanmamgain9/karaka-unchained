//! [`CompactionBasicPlugin`].

use std::sync::Arc;

use karaka_compaction::{CompactionEngine, SummaryErrorHooks};
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_model::ModelRegistry;
use karaka_session::SessionStore;
use karaka_token_meter::TokenMeter;

use crate::{BasicCompactionEngine, ResolvedConfig};

/// Provides the basic engine as the `dyn CompactionEngine` port. (dsh:
/// the `compaction-basic` row, which registers `ctx.compaction`.)
#[derive(Debug, Default)]
pub struct CompactionBasicPlugin {
    config: ResolvedConfig,
}

impl CompactionBasicPlugin {
    /// The plugin with a checked config ([`resolve_config`](crate::resolve_config)).
    pub fn new(config: ResolvedConfig) -> Self {
        Self { config }
    }
}

impl Plugin for CompactionBasicPlugin {
    fn name(&self) -> &str {
        "compaction-basic"
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<SessionStore>(),
            PortId::of::<TokenMeter>(),
            PortId::of::<ModelRegistry>(),
            PortId::of::<SummaryErrorHooks>(),
        ]
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn CompactionEngine>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let engine = BasicCompactionEngine::new(
            self.config.clone(),
            ctx.get::<SessionStore>(),
            ctx.get::<TokenMeter>(),
            ctx.get::<ModelRegistry>(),
            ctx.get::<SummaryErrorHooks>(),
        );
        ctx.provide::<dyn CompactionEngine>(Arc::new(engine));
        Ok(())
    }
}
