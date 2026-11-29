//! [`CompactionBasicPlugin`].

use std::fmt;
use std::sync::Arc;

use karaka_agent::{PreStepHooks, RequestErrorHooks};
use karaka_compaction::{CompactionEngine, SummaryErrorHooks};
use karaka_compaction_tool_result_pruner::ToolResultPruner;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_model::ModelRegistry;
use karaka_session::SessionStore;
use karaka_token_meter::TokenMeter;

use crate::auto::{Log, OverflowHandler, PressureListener};
use crate::{BasicCompactionEngine, ResolvedConfig, Summarizer};

/// Provides the basic engine as the `dyn CompactionEngine` port, and, with
/// `auto` on, compacts on its own: before each step for pressure, and on a
/// context overflow. (dsh: the `compaction-basic` row, which registers
/// `ctx.compaction` and its automatic listeners.)
#[derive(Default)]
pub struct CompactionBasicPlugin {
    config: ResolvedConfig,
    log: Option<Log>,
    summarizer: Option<Arc<dyn Summarizer>>,
    pruner: bool,
}

impl CompactionBasicPlugin {
    /// The plugin with a checked config ([`resolve_config`](crate::resolve_config)).
    pub fn new(config: ResolvedConfig) -> Self {
        Self {
            config,
            log: None,
            summarizer: None,
            pruner: false,
        }
    }

    /// Runs the [`ToolResultPruner`] port before every summary, which the
    /// plugin then requires. dsh looks the pruner up and runs it when one is
    /// mounted (`ctx.get('toolResultPruner')`); Karaka's kernel has no
    /// optional ports, so whoever mounts both says so.
    pub fn with_tool_result_pruner(mut self) -> Self {
        self.pruner = true;
        self
    }

    /// Summarizes with `summarizer` instead of a model call. (dsh: a
    /// subclass of `BasicCompactionEngine` overriding `summarize`.)
    pub fn with_summarizer(mut self, summarizer: Arc<dyn Summarizer>) -> Self {
        self.summarizer = Some(summarizer);
        self
    }

    /// Sends the plugin's lines, a compaction that landed and the warnings,
    /// to `log`. Without it they go nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = Some(log);
        self
    }
}

impl fmt::Debug for CompactionBasicPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompactionBasicPlugin")
            .field("config", &self.config)
            .field("log", &self.log.is_some())
            .field("summarizer", &self.summarizer.is_some())
            .field("pruner", &self.pruner)
            .finish()
    }
}

impl Plugin for CompactionBasicPlugin {
    fn name(&self) -> &str {
        "compaction-basic"
    }

    fn requires(&self) -> Vec<PortId> {
        let mut ports = vec![
            PortId::of::<SessionStore>(),
            PortId::of::<TokenMeter>(),
            PortId::of::<ModelRegistry>(),
            PortId::of::<SummaryErrorHooks>(),
        ];
        if self.pruner {
            ports.push(PortId::of::<ToolResultPruner>());
        }
        if self.config.auto {
            ports.extend([
                PortId::of::<PreStepHooks>(),
                PortId::of::<RequestErrorHooks>(),
            ]);
        }
        ports
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn CompactionEngine>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let sessions = ctx.get::<SessionStore>();
        let mut engine = BasicCompactionEngine::new(
            self.config.clone(),
            Arc::clone(&sessions),
            ctx.get::<TokenMeter>(),
            ctx.get::<ModelRegistry>(),
            ctx.get::<SummaryErrorHooks>(),
        );
        if let Some(summarizer) = &self.summarizer {
            engine = engine.with_summarizer(Arc::clone(summarizer));
        }
        if self.pruner {
            engine = engine.with_tool_result_pruner(ctx.get::<ToolResultPruner>());
        }
        let engine = Arc::new(engine);
        if self.config.auto {
            let log: Log = self.log.clone().unwrap_or_else(|| Arc::new(|_, _| {}));
            ctx.get::<PreStepHooks>().register(
                None,
                Arc::new(PressureListener::new(Arc::clone(&engine), Arc::clone(&log))),
            );
            let overflow = OverflowHandler::new(Arc::clone(&engine), log);
            sessions.listen(Arc::new(overflow.reset()));
            ctx.get::<RequestErrorHooks>().register(Arc::new(overflow));
        }
        ctx.provide::<dyn CompactionEngine>(engine);
        Ok(())
    }
}
