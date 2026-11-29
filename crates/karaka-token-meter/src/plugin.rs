//! [`TokenMeterPlugin`].

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_session_projection::SessionProjections;

use crate::{
    ContextBreakdownProjection, ContextPressureProjection, TokenMeter, TokenUsageProjection,
};

/// Provides [`TokenMeter`], and registers its three projection units.
/// (dsh: the `token-meter` plugin, which injects `sessionProjections`.)
#[derive(Debug, Default)]
pub struct TokenMeterPlugin;

impl Plugin for TokenMeterPlugin {
    fn name(&self) -> &str {
        "token-meter"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<TokenMeter>()]
    }

    fn requires(&self) -> Vec<PortId> {
        vec![PortId::of::<SessionProjections>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let projections = ctx.get::<SessionProjections>();
        // Kept for the runtime's life: plugins never unload.
        let _ = projections.register(TokenUsageProjection)?;
        let _ = projections.register(ContextPressureProjection)?;
        let _ = projections.register(ContextBreakdownProjection)?;
        ctx.provide(Arc::new(TokenMeter::new()));
        Ok(())
    }
}
