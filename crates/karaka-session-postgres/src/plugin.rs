//! [`PostgresSessionsPlugin`], which provides the backend as the
//! [`SessionPersistence`] port.

use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_session_persistence::SessionPersistence;

use crate::{Log, PostgresConfig, PostgresSessionPersistence};

/// Provides the [`SessionPersistence`] port with a
/// [`PostgresSessionPersistence`], and the persistence itself, for the
/// binary to close before it exits. (Play This Life: the
/// `session-persistence-postgres` row of `karaka.cordis.yml`.)
///
/// Its setup reads the URL and CA from the environment and connects: the
/// start fails on the plugin's refusals, a login that isn't the restricted
/// one, or tables that aren't there. It doesn't wait for the store's lock.
pub struct PostgresSessionsPlugin {
    config: PostgresConfig,
    log: Log,
}

impl PostgresSessionsPlugin {
    pub fn new(config: PostgresConfig) -> Self {
        Self {
            config,
            log: Arc::new(|_| {}),
        }
    }

    /// Where the two lines about the store's handover go. (The plugin
    /// writes them with `console.log`.)
    pub fn on_log(self, log: Log) -> Self {
        Self { log, ..self }
    }
}

impl std::fmt::Debug for PostgresSessionsPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresSessionsPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Plugin for PostgresSessionsPlugin {
    fn name(&self) -> &str {
        "session-persistence-postgres"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![
            PortId::of::<dyn SessionPersistence>(),
            PortId::of::<PostgresSessionPersistence>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let options = self
            .config
            .connect_options(|name| std::env::var(name).ok())?;
        let persistence =
            Arc::new(PostgresSessionPersistence::connect(options, Arc::clone(&self.log)).await?);
        ctx.provide(Arc::clone(&persistence) as Arc<dyn SessionPersistence>);
        ctx.provide(persistence);
        Ok(())
    }
}
