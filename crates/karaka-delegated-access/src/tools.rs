//! The grant on the application's tool calls. (Play This Life:
//! `DelegatedServerAuth.forExecution`, on `tools/pre-execute` and
//! `tools/execute`, both global and prepended.)
//!
//! An application tool's call finds its owner and the request its turn
//! serves, and runs under that request's grant
//! ([`karaka_server_auth::with_tool_authority`]), so its MCP request's
//! `tools` token carries it. A worker's call (an `assessment:` or
//! `memory:` user) runs with no grant; a call whose request has no live
//! grant fails before it is sent.

use std::sync::Arc;

use karaka_identity::{ApplicationOwner, KarakaIdentity};
use karaka_server_auth::{ToolAuthority, with_tool_authority};
use karaka_session::SessionStore;
use karaka_tools::{
    ExecuteFuture, ExecuteListener, ExecuteNext, PreExecuteFuture, PreExecuteListener,
    PreExecuteNext, ToolExecution,
};
use serde_json::Value;

use crate::admission::now_ms;
use crate::grants::Grants;

/// The message when a request's grant is gone. (Play This Life's.)
pub const NO_GRANT: &str = "This chat request no longer has tool access. Send a new message.";
/// The message for an application tool outside an owned chat.
pub const NOT_OWNED: &str = "Application tool requires an owned conversation.";

/// What a call runs under.
enum Access {
    /// Not one of the application's tools, or a worker's call: as it is.
    Pass,
    Granted(ToolAuthority),
}

/// The listener on both chains.
pub struct ToolAccess {
    /// `mcp__<server>__` of each of the application's MCP endpoints.
    pub prefixes: Vec<String>,
    pub grants: Arc<Grants>,
    pub identity: Arc<KarakaIdentity>,
    pub store: Arc<SessionStore>,
}

/// (Play This Life: `worker`, `/^(assessment|memory):/`.)
pub(crate) fn worker(owner: &ApplicationOwner) -> bool {
    let user = owner.user_id.as_str();
    user.starts_with("assessment:") || user.starts_with("memory:")
}

impl ToolAccess {
    async fn access(&self, call: &ToolExecution) -> Result<Access, String> {
        if !self
            .prefixes
            .iter()
            .any(|prefix| call.name.starts_with(prefix.as_str()))
        {
            return Ok(Access::Pass);
        }
        let session = call
            .agent
            .as_ref()
            .and_then(|agent| self.store.get(agent.id()));
        let owner = match &session {
            Some(session) => self
                .identity
                .owner_of_session(session)
                .await
                .map_err(|error| error.message)?,
            None => None,
        };
        let (Some(session), Some(owner)) = (session, owner) else {
            return Err(NOT_OWNED.into());
        };
        if worker(&owner) {
            return Ok(Access::Pass);
        }
        let events = session.events();
        let request_id = turn_request_id(&events);
        let grant = request_id.as_deref().and_then(|request| {
            self.grants
                .get(&owner, session.id().as_str(), request, now_ms())
        });
        let Some(grant) = grant else {
            return Err(NO_GRANT.into());
        };
        Ok(Access::Granted(ToolAuthority {
            application_id: owner.application_id.as_str().to_owned(),
            grant: grant.credential,
        }))
    }
}

/// The request the open turn serves: the last user message from the user
/// since the last `turn/start` (or the log's start), its `rpcId`. (Play
/// This Life: `forExecution`'s `requestId`.)
pub fn turn_request_id(entries: &[karaka_session::Entry]) -> Option<String> {
    let events: Vec<Value> = entries
        .iter()
        .filter(|entry| matches!(entry.event.event_type(), "turn/start" | "user/message"))
        .filter_map(|entry| serde_json::to_value(entry).ok())
        .collect();
    let start = events
        .iter()
        .rposition(|event| event["type"] == "turn/start")
        .unwrap_or(0);
    events[start..]
        .iter()
        .rev()
        .find(|event| event["type"] == "user/message" && event["data"]["source"]["kind"] == "user")
        .and_then(|event| event["data"]["source"]["rpcId"].as_str())
        .map(str::to_owned)
}

impl PreExecuteListener for ToolAccess {
    fn decide<'a>(
        &'a self,
        call: &'a ToolExecution,
        next: PreExecuteNext<'a>,
    ) -> PreExecuteFuture<'a> {
        Box::pin(async move {
            self.access(call).await?;
            next.run().await
        })
    }
}

impl ExecuteListener for ToolAccess {
    fn around<'a>(&'a self, call: &'a ToolExecution, next: ExecuteNext<'a>) -> ExecuteFuture<'a> {
        Box::pin(async move {
            match self.access(call).await? {
                Access::Pass => next.run().await,
                Access::Granted(authority) => with_tool_authority(authority, next.run()).await,
            }
        })
    }
}
