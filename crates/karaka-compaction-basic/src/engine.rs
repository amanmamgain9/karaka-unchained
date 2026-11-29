//! [`BasicCompactionEngine`]: when to compact, and how. (dsh:
//! `BasicCompactionEngine`, `compaction-basic/src/index.ts:113-452`.)

use std::fmt;
use std::sync::Arc;

use karaka_agent::{Agent, Cancellation};
use karaka_compaction::{
    CompactionEngine, CompactionError, CompactionFuture, CompactionResult, CompactionTrigger,
    SummaryErrorHooks,
};
use karaka_compaction_tool_result_pruner::ToolResultPruner;
use karaka_model::ModelRegistry;
use karaka_session::{Seq, Session, SessionStore};
use karaka_token_meter::{TokenMeasurement, TokenMeter};

use crate::config::{
    ResolvedConfig, Target, TargetPressureConfigError, resolve_compact_spec, resolve_target_policy,
};
use crate::region::{assert_no_active_compaction, select_compactable_range};
use crate::summarizer::{
    SummarizationInput, SummarizeError, Summarizer, SummaryResult, summarize_with_model,
};

/// Why an automatic compaction didn't happen, telling apart a policy that
/// can't fit the target's window, which dsh warns about once a target.
#[derive(Debug)]
pub enum EngineError {
    /// The target's window can't hold the policy. (`TargetPressureConfigError`.)
    TargetPressure(TargetPressureConfigError),
    /// Anything else.
    Compaction(CompactionError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetPressure(error) => error.fmt(f),
            Self::Compaction(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<CompactionError> for EngineError {
    fn from(error: CompactionError) -> Self {
        Self::Compaction(error)
    }
}

impl From<EngineError> for CompactionError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TargetPressure(error) => Self::Failed(error.message),
            EngineError::Compaction(error) => error,
        }
    }
}

/// The basic engine: the token meter prices pressure, retention and the
/// summary; one model call summarizes, unless a [`Summarizer`] of one's
/// own is given.
pub struct BasicCompactionEngine {
    pub(crate) config: ResolvedConfig,
    sessions: Arc<SessionStore>,
    pub(crate) meter: Arc<TokenMeter>,
    models: Arc<ModelRegistry>,
    pub(crate) hooks: Arc<SummaryErrorHooks>,
    summarizer: Option<Arc<dyn Summarizer>>,
    pruner: Option<Arc<ToolResultPruner>>,
}

impl BasicCompactionEngine {
    pub fn new(
        config: ResolvedConfig,
        sessions: Arc<SessionStore>,
        meter: Arc<TokenMeter>,
        models: Arc<ModelRegistry>,
        hooks: Arc<SummaryErrorHooks>,
    ) -> Self {
        Self {
            config,
            sessions,
            meter,
            models,
            hooks,
            summarizer: None,
            pruner: None,
        }
    }

    /// Prunes oversized tool results, model-free, before any summary: on
    /// pressure once it qualifies, and first on an overflow. (dsh: the
    /// optional `ctx.toolResultPruner`, `index.ts:289-299` and `321-327`.)
    pub fn with_tool_result_pruner(mut self, pruner: Arc<ToolResultPruner>) -> Self {
        self.pruner = Some(pruner);
        self
    }

    /// Runs the pruner, if there is one, and measures again.
    fn prune(
        &self,
        session: &Session,
        measurement: TokenMeasurement,
    ) -> Result<TokenMeasurement, CompactionError> {
        match &self.pruner {
            Some(pruner) => {
                pruner
                    .prune_session(session)
                    .map_err(CompactionError::Failed)?;
                self.measure(session)
            }
            None => Ok(measurement),
        }
    }

    /// Summarizes with `summarizer` instead of a model call. (dsh: a
    /// subclass's `summarize`.)
    pub fn with_summarizer(mut self, summarizer: Arc<dyn Summarizer>) -> Self {
        self.summarizer = Some(summarizer);
        self
    }

    pub fn config(&self) -> &ResolvedConfig {
        &self.config
    }

    /// [`CompactionEngine::compact_if_needed`], telling a target whose
    /// window can't hold the policy apart. (`compactIfNeeded`,
    /// `index.ts:269-354`.)
    ///
    /// Nothing happens before a request has been routed. Pressure resolves
    /// the target's window, compacts once the latest request's pressure
    /// reaches the threshold, and tries again while it stays there, up to
    /// `compactionRetries` more times. An overflow skips the threshold and
    /// the retention, to force one balanced reduction.
    ///
    /// # Errors
    ///
    /// The target has no window, the policy doesn't fit it, a compaction
    /// is open, a compaction failed, or pressure stayed above the
    /// threshold.
    pub async fn compact_for(
        &self,
        agent: &Arc<dyn Agent>,
        trigger: CompactionTrigger,
        cancel: &Cancellation,
    ) -> Result<Option<CompactionResult>, EngineError> {
        let Some(session) = self.sessions.get(agent.id()) else {
            return Ok(None);
        };
        let Some(header) = session.request_header() else {
            return Ok(None);
        };
        let Some(target) = agent
            .request_target()
            .filter(|target| !target.provider.is_empty() && !target.model.is_empty())
            .map(|target| Target::new(target.provider, target.model))
        else {
            return Ok(None);
        };
        let policy = resolve_target_policy(&self.config, &target);
        let mut measurement = self.measure(&session)?;

        if trigger == CompactionTrigger::ContextOverflow {
            // An overflow always qualifies: the model-free pass first.
            measurement = self.prune(&session, measurement)?;
            let Some((start, end)) = select_compactable_range(&session, &measurement, 0)
                .map_err(CompactionError::Failed)?
            else {
                return Ok(None);
            };
            return Ok(Some(
                self.compact_surface_region(&session, start, end, agent, Some(cancel))
                    .await?,
            ));
        }

        let info = self
            .models
            .resolve_model_info(&target.provider, &target.model)
            .map_err(|error| CompactionError::Failed(error.message))?;
        assert_no_active_compaction(&session, "automatic pressure compaction")
            .map_err(CompactionError::from)?;
        let Some(context_window) = info.context_window else {
            return Err(EngineError::TargetPressure(TargetPressureConfigError {
                target_key: target.key(),
                message: format!(
                    "compaction-basic: no context capacity for {}; configure contextWindow on that adapter model",
                    target.key()
                ),
            }));
        };
        // The routed request's own cap, else the route's default; none
        // reserves nothing (`reservedCompletionTokens`, `index.ts:65-68`).
        let reserved = header
            .config
            .max_tokens
            .or(info.default_max_tokens.map(u64::from))
            .unwrap_or(0);
        let spec = resolve_compact_spec(&policy, context_window, reserved)
            .map_err(EngineError::TargetPressure)?;
        if measurement.total_tokens < spec.threshold_tokens {
            return Ok(None);
        }
        // Once pressure qualifies, the model-free pass lands before a range
        // is chosen, and may be enough.
        measurement = self.prune(&session, measurement)?;
        if measurement.total_tokens < spec.threshold_tokens {
            return Ok(None);
        }

        let mut result = None;
        for _ in 0..=spec.compaction_retries {
            let Some((start, end)) =
                select_compactable_range(&session, &measurement, spec.retain_tokens)
                    .map_err(CompactionError::Failed)?
            else {
                if result.is_none() {
                    return Ok(None);
                }
                break;
            };
            result = Some(
                self.compact_surface_region(&session, start, end, agent, Some(cancel))
                    .await?,
            );
            measurement = self.measure(&session)?;
            if measurement.total_tokens < spec.threshold_tokens {
                return Ok(result);
            }
        }
        Err(CompactionError::Failed(format!(
            "compaction still above threshold after {} compaction attempts ({} estimated tokens >= threshold {})",
            spec.compaction_retries + 1,
            measurement.total_tokens,
            spec.threshold_tokens
        ))
        .into())
    }

    /// The session's pressure and surface now.
    pub(crate) fn measure(&self, session: &Session) -> Result<TokenMeasurement, CompactionError> {
        self.meter
            .measure(session, None)
            .map_err(CompactionError::Failed)
    }

    /// One summary: the given summarizer's, or the model call under the
    /// target's policy. The wait ends when the turn is cancelled.
    /// (`summarize`, `index.ts:247-262`.)
    pub(crate) async fn summarize(
        &self,
        input: &SummarizationInput,
        agent: &Arc<dyn Agent>,
        session: &Session,
        cancel: Option<&Cancellation>,
    ) -> Result<SummaryResult, SummarizeError> {
        let work = async {
            match &self.summarizer {
                Some(summarizer) => summarizer.summarize(input, agent, session, cancel).await,
                None => {
                    let policy = agent
                        .request_target()
                        .filter(|target| !target.provider.is_empty() && !target.model.is_empty())
                        .map(|target| {
                            let policy = resolve_target_policy(
                                &self.config,
                                &Target::new(target.provider, target.model),
                            );
                            (
                                policy.summarization_provider,
                                policy.summarization_model,
                                policy.max_tokens,
                            )
                        })
                        .unwrap_or_else(|| {
                            (
                                self.config.summarization_provider.clone(),
                                self.config.summarization_model.clone(),
                                self.config.max_tokens,
                            )
                        });
                    let (provider, model, max_tokens) = policy;
                    let configured = (!provider.is_empty()).then_some((provider, model));
                    summarize_with_model(&self.models, configured, max_tokens, input, agent).await
                }
            }
        };
        match cancel {
            Some(cancel) => tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(SummarizeError::aborted()),
                result = work => result,
            },
            None => work.await,
        }
    }
}

impl fmt::Debug for BasicCompactionEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicCompactionEngine")
            .field("config", &self.config)
            .field("summarizer", &self.summarizer.is_some())
            .field("pruner", &self.pruner.is_some())
            .finish_non_exhaustive()
    }
}

impl CompactionEngine for BasicCompactionEngine {
    fn compact_if_needed<'a>(
        &'a self,
        agent: &'a Arc<dyn Agent>,
        trigger: CompactionTrigger,
        cancel: &'a Cancellation,
    ) -> CompactionFuture<'a, Option<CompactionResult>> {
        Box::pin(async move { Ok(self.compact_for(agent, trigger, cancel).await?) })
    }

    /// (`compactRegion`, `index.ts:358-383`.)
    fn compact_region<'a>(
        &'a self,
        start: Seq,
        end: Seq,
        agent: &'a Arc<dyn Agent>,
        cancel: Option<&'a Cancellation>,
    ) -> CompactionFuture<'a, CompactionResult> {
        Box::pin(async move {
            let session = self.sessions.get(agent.id()).ok_or_else(|| {
                CompactionError::Failed(format!("session \"{}\" not found", agent.id()))
            })?;
            self.compact_surface_region(&session, start, end, agent, cancel)
                .await
        })
    }
}
