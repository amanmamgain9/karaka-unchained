//! Whose request a tool call serves: the application, and the grant its
//! admission gave, for as long as the call runs. (Play This Life:
//! `DelegatedServerAuth.authority`, an `AsyncLocalStorage` set around each
//! application tool's execution.)
//!
//! A task-local: the call's MCP request asks [`ServerAuth::authorize_tools`]
//! for its header while it is polled inside the scope, and concurrent
//! calls each see their own. A request outside any scope, such as the
//! connection's `initialize` or `tools/list`, or a worker's call, has no
//! authority, so its `tools` token carries no grant.
//!
//! [`ServerAuth::authorize_tools`]: crate::ServerAuth::authorize_tools

use std::future::Future;

use crate::AuthFuture;

/// The application and the grant one tool call runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAuthority {
    pub application_id: String,
    /// The application's grant, unopened.
    pub grant: String,
}

/// The port for calls Karaka makes to the application for a chat outside any
/// tool call, such as reading its photos. (Karaka's own.)
pub trait ChatAuthority: Send + Sync {
    /// Whose authority the chat `session_id` has now, or `None` when it has
    /// none: nobody owns it, it is a worker's, or every grant given for it
    /// has expired.
    ///
    /// # Errors
    ///
    /// The chat's owner couldn't be read.
    fn chat_authority<'a>(&'a self, session_id: &'a str) -> AuthFuture<'a, Option<ToolAuthority>>;
}

tokio::task_local! {
    static AUTHORITY: ToolAuthority;
}

/// Runs `future` under `authority`. (Play This Life: `authority.run`.)
pub async fn with_tool_authority<F: Future>(authority: ToolAuthority, future: F) -> F::Output {
    AUTHORITY.scope(authority, future).await
}

/// The authority of the call being polled, if any.
pub fn tool_authority() -> Option<ToolAuthority> {
    AUTHORITY.try_with(Clone::clone).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn each_call_sees_its_own_authority() {
        let authority = |grant: &str| ToolAuthority {
            application_id: "app".into(),
            grant: grant.into(),
        };
        assert_eq!(tool_authority(), None);
        let seen = |grant: &'static str| {
            with_tool_authority(authority(grant), async move {
                tokio::task::yield_now().await;
                tool_authority().map(|authority| authority.grant)
            })
        };
        let (first, second) = tokio::join!(seen("g1"), seen("g2"));
        assert_eq!(
            (first.as_deref(), second.as_deref()),
            (Some("g1"), Some("g2"))
        );
        assert_eq!(tool_authority(), None);
    }
}
