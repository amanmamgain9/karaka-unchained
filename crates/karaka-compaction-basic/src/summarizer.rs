//! The summarizer: one model call that condenses a span of the history,
//! and the framing that makes its answer the checkpoint. (dsh:
//! `compaction-basic/src/summarizer.ts`.)
//!
//! The call replays the conversation's own prefix, the system prompt, the
//! tools and the span, and asks for the checkpoint in a last user message,
//! so the provider's cache of that prefix is reused.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use karaka_agent::{Agent, Cancellation};
use karaka_model::{
    FinishReason, Message, ModelRegistry, Request, RequestPurpose, ToolSchema, complete,
};
use karaka_session::{AssistantMessage, ContentBlock, History, Session, TokenUsage};
use serde_json::Value;

/// Opens the summary inside the checkpoint (`summarizer.ts:22`).
pub const SUMMARY_OPEN_TAG: &str = "<compacted-summary>";

/// Closes it (`summarizer.ts:23`).
pub const SUMMARY_CLOSE_TAG: &str = "</compacted-summary>";

/// The instruction, sent as the last user message after the replayed
/// conversation. (dsh: `COMPACTION_INSTRUCTION`, `summarizer.ts:32-67`.)
pub const COMPACTION_INSTRUCTION: &str = concat!(
    "You are now acting as a compaction engine for this AI coding assistant. Condense the conversation ABOVE into a structured checkpoint that lets another model resume the work with no loss of essential context.\n",
    "\n",
    "Output EXACTLY the Markdown structure below: keep every section, in order. Use terse bullets, not prose paragraphs. Write \"(none)\" for an empty section — never drop a section.\n",
    "\n",
    "## Primary Request and Intent\n",
    "- [the user's original and evolving goals; quote verbatim where the exact wording matters]\n",
    "\n",
    "## Key Technical Concepts\n",
    "- [technologies, frameworks, patterns, and conventions in play]\n",
    "\n",
    "## Files and Code\n",
    "- [exact path: why it matters, key changes or snippets]\n",
    "\n",
    "## Errors and Fixes\n",
    "- [error: how it was resolved, plus any related user feedback]\n",
    "\n",
    "## Pending Jobs\n",
    "- [explicitly requested work not yet completed]\n",
    "\n",
    "## Current Work\n",
    "- [precisely what was in progress at this checkpoint]\n",
    "\n",
    "## Next Step\n",
    "- [the single next action, directly in line with the most recent request, or \"(none)\"]\n",
    "\n",
    "## Critical Context\n",
    "- [decisions and their rationale, constraints, user preferences, open questions, data needed to continue]\n",
    "\n",
    "Rules:\n",
    "- Write concise English engineering prose. Preserve exact file paths, commands, error strings, identifiers, numeric values, function signatures, and syntax fragments.\n",
    "- Capture user feedback and explicit instructions faithfully, especially corrections.\n",
    "- Do NOT mention this summarization request or that the context was compacted.\n",
    "- Output only the checkpoint text: do not call any tool or take any other action.\n",
    "- If the conversation already contains a <compacted-summary> block, it is a PRIOR checkpoint. Do not copy it forward verbatim: preserve still-true facts, drop stale ones, and merge newer information into a single consolidated summary under the same structure.",
);

/// What makes the checkpoint established context. (dsh:
/// `CHECKPOINT_PREAMBLE`, `summarizer.ts:70-71`.)
pub const CHECKPOINT_PREAMBLE: &str = "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. Treat the captured context as established background and build on it without restating it. Continue the task directly from the messages that follow, without acknowledging this checkpoint.";

/// dsh's code for a summary cut off by its output limit
/// (`summarizer.ts:205`).
pub const MAX_TOKENS: &str = "MAX_TOKENS";

/// The code a cancelled summary fails with, as dsh's adapters abort.
pub const ABORTED: &str = "ABORTED";

/// The span to condense, as the conversation's last request had it.
/// (`SummarizationInput`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SummarizationInput {
    /// The request header's tools, as v4 JSON; `None` when it had none.
    pub tools: Option<Vec<Value>>,
    /// The system prompt at node 0, when there is one, and the span's
    /// messages, in surface order.
    pub history: History,
}

/// How the summary was made, and its whole output.
#[derive(Clone, Debug, PartialEq)]
pub enum SummaryCall {
    /// One model call through the registry, its whole output kept: the
    /// summary event says `llmStreamCall: true`.
    Model { raw_output: Vec<ContentBlock> },
    /// Some other summarizer, which may keep its output.
    Other {
        raw_output: Option<Vec<ContentBlock>>,
    },
}

/// A summary, and the call that made it. (`SummaryResult`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryResult {
    /// Text blocks only.
    pub summary: Vec<ContentBlock>,
    pub call: SummaryCall,
    /// The route the call went to.
    pub provider: String,
    pub model: String,
    pub max_tokens: Option<u64>,
    pub usage: Option<TokenUsage>,
}

/// Why a summary couldn't be made: dsh's message and, where it has one,
/// its code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarizeError {
    pub message: String,
    pub code: Option<String>,
}

impl SummarizeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    pub fn coded(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code.into()),
        }
    }

    /// The error a cancelled summary fails with.
    pub fn aborted() -> Self {
        Self::coded("summarization aborted", ABORTED)
    }
}

impl fmt::Display for SummarizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for SummarizeError {}

/// What a summarizer resolves to.
pub type SummaryFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SummaryResult, SummarizeError>> + Send + 'a>>;

/// A summarizer of one's own, in place of the model call: dsh's subclass
/// hook, `summarize` (`index.ts:247-262`). The engine stops waiting for it
/// when the turn is cancelled.
pub trait Summarizer: Send + Sync {
    fn summarize<'a>(
        &'a self,
        input: &'a SummarizationInput,
        agent: &'a Arc<dyn Agent>,
        session: &'a Session,
        cancel: Option<&'a Cancellation>,
    ) -> SummaryFuture<'a>;
}

/// The default summary: one call to the configured route and model, else
/// to where the agent's requests go, with the input replayed and the
/// instruction last. (dsh: `summarizeWithLlm`, `summarizer.ts:120-181`.)
///
/// # Errors
///
/// No target, no model under its route, a failed call, an answer cut off
/// by its limit, or one with no text, in dsh's words.
pub async fn summarize_with_model(
    models: &ModelRegistry,
    configured: Option<(String, String)>,
    max_tokens: u64,
    input: &SummarizationInput,
    agent: &Arc<dyn Agent>,
) -> Result<SummaryResult, SummarizeError> {
    let target = configured.or_else(|| {
        agent
            .request_target()
            .filter(|target| !target.provider.is_empty() && !target.model.is_empty())
            .map(|target| (target.provider, target.model))
    });
    let Some((route, model_id)) = target else {
        return Err(SummarizeError::new(
            "no provider/model available for summarization: set both BasicCompactionConfig summarization fields, route one request, or set both AgentOptions fields",
        ));
    };
    let model = models.get(&route).ok_or_else(|| {
        SummarizeError::coded(
            format!("no adapter registered for provider \"{route}\""),
            "NO_ADAPTER",
        )
    })?;
    let mut messages = input.history.messages.clone();
    messages.push(Message::user(COMPACTION_INSTRUCTION));
    let mut request = Request::new(model_id.clone(), messages);
    request.system = input.history.system.clone();
    request.tools = input
        .tools
        .iter()
        .flatten()
        .filter_map(tool_schema)
        .collect();
    request.max_tokens = Some(u32::try_from(max_tokens).unwrap_or(u32::MAX));
    // The session, and what the call is for (`summarizer.ts:159-160`).
    request.session_id = Some(agent.id().as_str().to_owned());
    request.purpose = Some(RequestPurpose::Compaction);

    let response = complete(model.as_ref(), request)
        .await
        .map_err(|error| SummarizeError::coded(error.message.clone(), error.kind.code()))?;
    if response.finish == FinishReason::MaxTokens {
        return Err(SummarizeError::coded(
            "summarization truncated at the token cap (incomplete checkpoint)",
            MAX_TOKENS,
        ));
    }
    let raw_output =
        AssistantMessage::from_model("", model.provider(), &model_id, &response.message.content)
            .content;
    let summary: Vec<ContentBlock> = raw_output
        .iter()
        .filter(|block| matches!(block, ContentBlock::Text(_)))
        .cloned()
        .collect();
    let has_text = summary
        .iter()
        .any(|block| matches!(block, ContentBlock::Text(text) if !text.text.trim().is_empty()));
    if !has_text {
        return Err(SummarizeError::new(
            "summarization produced no text summary content",
        ));
    }
    Ok(SummaryResult {
        summary,
        call: SummaryCall::Model { raw_output },
        provider: route,
        model: model_id,
        max_tokens: Some(max_tokens),
        usage: response.usage.map(TokenUsage::from),
    })
}

/// The summary in the checkpoint's framing. (`frameSummary`,
/// `summarizer.ts:188-194`.)
pub fn frame_summary(summary: &[ContentBlock]) -> Vec<ContentBlock> {
    let mut framed = vec![ContentBlock::text(format!(
        "{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}"
    ))];
    framed.extend(summary.iter().cloned());
    framed.push(ContentBlock::text(SUMMARY_CLOSE_TAG));
    framed
}

/// A header tool, `{ name, description, parameters }`, as the model takes
/// it.
fn tool_schema(tool: &Value) -> Option<ToolSchema> {
    Some(ToolSchema {
        name: tool.get("name")?.as_str()?.to_owned(),
        description: tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        parameters: tool.get("parameters")?.to_string(),
    })
}
