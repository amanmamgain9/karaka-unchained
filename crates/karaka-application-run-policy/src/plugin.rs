//! [`RunPolicyPlugin`], which mounts the policy's hooks.

use std::sync::Arc;

use karaka_agent::{Agents, PreStepHooks};
use karaka_identity::KarakaIdentity;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_server_auth::ServiceCredentials;
use karaka_session::{SessionListener, SessionStore};
use karaka_tools::ToolRegistry;
use karaka_user_approval::ApprovalService;
use karaka_user_questions::UserQuestions;

use crate::policy::Hooks;
use crate::{Log, RunPolicy, RunPolicyConfig};

/// Mounts the run policy: the tool guard, the step limit, the time budget
/// and usage delivery, for the sessions the configured application owns.
/// It provides [`RunPolicy`]. (Play This Life: the
/// `application-run-policy` row of `karaka.cordis.yml`.)
pub struct RunPolicyPlugin {
    config: RunPolicyConfig,
    log: Log,
}

impl RunPolicyPlugin {
    pub fn new(config: RunPolicyConfig) -> Self {
        Self {
            config,
            log: Arc::new(|_| {}),
        }
    }

    /// Where the policy's failure lines go. (The plugin writes them with
    /// `console.error`.)
    pub fn on_log(self, log: Log) -> Self {
        Self { log, ..self }
    }
}

impl std::fmt::Debug for RunPolicyPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunPolicyPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Plugin for RunPolicyPlugin {
    fn name(&self) -> &str {
        "application-run-policy"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<RunPolicy>()]
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<SessionStore>(),
            PortId::of::<KarakaIdentity>(),
            PortId::of::<dyn Agents>(),
            PortId::of::<PreStepHooks>(),
            PortId::of::<ToolRegistry>(),
            PortId::of::<UserQuestions>(),
            PortId::of::<ApprovalService>(),
            PortId::of::<dyn ServiceCredentials>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let store = ctx.get::<SessionStore>();
        let policy = RunPolicy::new(
            self.config.clone(),
            Arc::clone(&store),
            ctx.get::<KarakaIdentity>(),
            ctx.get::<dyn Agents>(),
            ctx.get::<dyn ServiceCredentials>(),
            Arc::clone(&self.log),
        )?;
        let hooks = || Arc::new(Hooks(Arc::downgrade(&policy)));
        // Kept for the runtime's life: plugins never unload.
        let _ = ctx.get::<ToolRegistry>().guard(None, hooks());
        ctx.get::<PreStepHooks>().register(None, hooks());
        store.listen(hooks() as Arc<dyn SessionListener>);
        // At the front, so the clock stops around every answerer, the
        // browser's and the terminal's included, whenever they were added.
        let _ = ctx.get::<UserQuestions>().answerer_first(None, hooks());
        let _ = ctx.get::<ApprovalService>().answerer_first(None, hooks());
        policy.start_retry();
        if policy.flush_usage().await.is_err() {
            (self.log)("Application usage delivery will retry.");
        }
        ctx.provide(policy);
        Ok(())
    }
}
