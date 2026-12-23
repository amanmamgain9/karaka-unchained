//! [`WebPlugin`], which provides the seam as a port. (dsh: the `WebRuntime`
//! service, `ctx.web`, mounted as the `web` row.)

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

use crate::runtime::{EnvLookup, WebConfig, WebRuntime};

/// Provides an empty [`WebRuntime`]. Provider plugins, such as DeepSeek's
/// search, require it and register into it.
pub struct WebPlugin {
    config: WebConfig,
    lookup: Option<EnvLookup>,
}

impl WebPlugin {
    /// The seam, reading `DSH_WEB_SEARCH_PROVIDER` and
    /// `DSH_WEB_FETCH_PROVIDER` from the process environment.
    pub fn new(config: WebConfig) -> Self {
        Self {
            config,
            lookup: None,
        }
    }

    /// Reads the environment through `lookup` instead; for tests.
    #[must_use]
    pub fn with_lookup(mut self, lookup: EnvLookup) -> Self {
        self.lookup = Some(lookup);
        self
    }
}

impl std::fmt::Debug for WebPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Plugin for WebPlugin {
    fn name(&self) -> &str {
        "web"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<WebRuntime>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let runtime = match &self.lookup {
            Some(lookup) => WebRuntime::with_lookup(self.config.clone(), Arc::clone(lookup)),
            None => WebRuntime::new(self.config.clone()),
        };
        ctx.provide(Arc::new(runtime));
        Ok(())
    }
}
