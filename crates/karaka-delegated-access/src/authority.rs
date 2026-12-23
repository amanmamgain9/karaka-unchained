//! Whose authority a chat has outside its tool calls: its newest grant.
//! (Karaka's own.)
//!
//! A tool call runs under the grant of the request its turn serves
//! ([`turn_request_id`](crate::turn_request_id)). A chat's photos can't:
//! compaction runs as a turn starts, before the message that started it is
//! logged, and it reads the photos of the messages it condenses. Every grant
//! of a chat names the same user and chat, so any one still good will do,
//! and the newest lasts longest.

use std::sync::Arc;

use karaka_identity::KarakaIdentity;
use karaka_server_auth::{AuthFuture, ChatAuthority, ToolAuthority};
use karaka_session::SessionId;

use crate::admission::now_ms;
use crate::grants::Grants;
use crate::tools::worker;

/// [`ChatAuthority`] from the grants admission gave. After a restart a chat
/// has none until its next prompt.
pub struct GrantedChats {
    pub grants: Arc<Grants>,
    pub identity: Arc<KarakaIdentity>,
}

impl ChatAuthority for GrantedChats {
    fn chat_authority<'a>(&'a self, session_id: &'a str) -> AuthFuture<'a, Option<ToolAuthority>> {
        Box::pin(async move {
            let owner = self
                .identity
                .owner_of_id(&SessionId::new(session_id))
                .await
                .map_err(|error| error.message)?;
            let Some(owner) = owner.filter(|owner| !worker(owner)) else {
                return Ok(None);
            };
            let grant = self.grants.newest(&owner, session_id, now_ms());
            Ok(grant.map(|grant| ToolAuthority {
                application_id: owner.application_id.as_str().to_owned(),
                grant: grant.credential,
            }))
        })
    }
}
