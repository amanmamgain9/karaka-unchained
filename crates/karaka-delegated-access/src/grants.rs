//! The grants admission gave, one per request of one user's chat, kept
//! until they expire. (Play This Life: `DelegatedServerAuth`'s `grants`,
//! `saveGrant` and `grantKey`.)
//!
//! A grant is the application's `karaka-grant+jwt` (`docs/service-tokens.md`,
//! "The user grant"), held unopened: Karaka only hands it back on the
//! request's tool calls, and knows its expiry from the admission's
//! `expiresAt`. Play This Life's answer named it `toolCredential`; the
//! contract names it `grant`.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use karaka_identity::ApplicationOwner;
use serde_json::{Map, Value};

use crate::failure::Failure;

/// JavaScript's `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// One admitted request's grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The grant itself, unopened. (`grant`; Play This Life's
    /// `toolCredential`.)
    pub credential: String,
    /// When it expires, in milliseconds since the epoch. (`expiresAt`.)
    pub expires_at: u64,
}

/// (Play This Life: `grantKey`, the owner's three ids, the chat and the
/// request.)
type Key = (String, String, String, String, String);

fn key(owner: &ApplicationOwner, chat_id: &str, request_id: &str) -> Key {
    (
        owner.application_id.as_str().to_owned(),
        owner.tenant_id.as_str().to_owned(),
        owner.user_id.as_str().to_owned(),
        chat_id.to_owned(),
        request_id.to_owned(),
    )
}

/// The grants, for the runtime's life.
#[derive(Debug, Default)]
pub struct Grants {
    grants: Mutex<HashMap<Key, Saved>>,
}

#[derive(Debug)]
struct Saved {
    grant: Grant,
    /// Above that of every grant saved before it and still kept.
    order: u64,
}

impl Grants {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps the grant of an admission's response for one request, at
    /// `now` (milliseconds), dropping those expired. (Play This Life:
    /// `saveGrant`.)
    ///
    /// # Errors
    ///
    /// `Invalid tool grant.` (503): no `grant` string, or an
    /// `expiresAt` that isn't a safe integer after `now`.
    pub fn save(
        &self,
        owner: &ApplicationOwner,
        chat_id: &str,
        request_id: &str,
        admitted: &Map<String, Value>,
        now: u64,
    ) -> Result<(), Failure> {
        let invalid = || Failure::new("Invalid tool grant.", 503);
        let credential = match admitted.get("grant") {
            Some(Value::String(credential)) if !credential.is_empty() => credential.clone(),
            _ => return Err(invalid()),
        };
        let expires_at = admitted
            .get("expiresAt")
            .and_then(Value::as_f64)
            .filter(|at| at.fract() == 0.0 && at.abs() <= MAX_SAFE_INTEGER && *at > now as f64)
            .ok_or_else(invalid)?;
        let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
        grants.retain(|_, saved| saved.grant.expires_at > now);
        let last = grants.values().map(|saved| saved.order).max();
        let saved = Saved {
            grant: Grant {
                credential,
                expires_at: expires_at as u64,
            },
            order: last.map_or(0, |order| order + 1),
        };
        grants.insert(key(owner, chat_id, request_id), saved);
        Ok(())
    }

    /// The grant of one request, unless it has expired by `now`
    /// (milliseconds).
    pub fn get(
        &self,
        owner: &ApplicationOwner,
        chat_id: &str,
        request_id: &str,
        now: u64,
    ) -> Option<Grant> {
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key(owner, chat_id, request_id))
            .map(|saved| saved.grant.clone())
            .filter(|grant| grant.expires_at > now)
    }

    /// The grant saved last for `owner`'s chat, whichever request it was
    /// for, among those still good at `now` (milliseconds). Karaka's own,
    /// for a call that serves the chat rather than one request.
    pub fn newest(&self, owner: &ApplicationOwner, chat_id: &str, now: u64) -> Option<Grant> {
        // The request id left out, so the first four parts are compared.
        let wanted = key(owner, chat_id, "");
        self.grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|((app, tenant, user, chat, _), saved)| {
                (app, tenant, user, chat) == (&wanted.0, &wanted.1, &wanted.2, &wanted.3)
                    && saved.grant.expires_at > now
            })
            .max_by_key(|(_, saved)| saved.order)
            .map(|(_, saved)| saved.grant.clone())
    }
}

#[cfg(test)]
mod tests {
    use karaka_identity::{ApplicationId, TenantId, UserId};
    use serde_json::json;

    use super::*;

    fn owner(user: &str) -> ApplicationOwner {
        ApplicationOwner {
            application_id: ApplicationId::new("app"),
            tenant_id: TenantId::new("tenant"),
            user_id: UserId::new(user),
        }
    }

    fn admitted(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_grant_is_kept_per_owner_chat_and_request_until_it_expires() {
        let grants = Grants::new();
        let user = owner("user");
        grants
            .save(
                &user,
                "chat",
                "r1",
                &admitted(json!({ "grant": "g1", "expiresAt": 2000 })),
                1000,
            )
            .unwrap();
        assert_eq!(
            grants.get(&user, "chat", "r1", 1999).unwrap().credential,
            "g1"
        );
        assert_eq!(grants.get(&user, "chat", "r1", 2000), None);
        assert_eq!(grants.get(&owner("other"), "chat", "r1", 1000), None);
        assert_eq!(grants.get(&user, "chat", "r2", 1000), None);
        assert_eq!(grants.get(&user, "other", "r1", 1000), None);
        // A later save drops what has expired.
        grants
            .save(
                &user,
                "chat",
                "r2",
                &admitted(json!({ "grant": "g2", "expiresAt": 9000 })),
                3000,
            )
            .unwrap();
        assert_eq!(grants.grants.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_chats_newest_grant_is_the_last_saved_that_still_lives() {
        let grants = Grants::new();
        let user = owner("user");
        let save =
            |owner: &ApplicationOwner, chat: &str, request: &str, grant: &str, until: u64| {
                let admitted = admitted(json!({ "grant": grant, "expiresAt": until }));
                grants.save(owner, chat, request, &admitted, 0).unwrap();
            };
        let newest = |now: u64| {
            let grant = grants.newest(&user, "chat", now);
            grant.map(|grant| grant.credential)
        };
        assert_eq!(newest(0), None);
        save(&user, "chat", "r1", "g1", 9000);
        save(&user, "chat", "r2", "g2", 2000);
        save(&owner("other"), "chat", "r3", "another user's", 9000);
        save(&user, "other", "r4", "another chat's", 9000);
        // The last saved, not the one that lasts longest.
        assert_eq!(newest(1999).as_deref(), Some("g2"));
        assert_eq!(newest(2000).as_deref(), Some("g1"));
        assert_eq!(newest(9000), None);
        // A request admitted again is the newest again.
        save(&user, "chat", "r1", "g3", 9000);
        assert_eq!(newest(0).as_deref(), Some("g3"));
    }

    #[test]
    fn an_admission_without_a_usable_grant_is_refused() {
        let grants = Grants::new();
        for value in [
            json!({}),
            json!({ "grant": "", "expiresAt": 2000 }),
            json!({ "grant": 7, "expiresAt": 2000 }),
            json!({ "grant": "g", "expiresAt": 1000 }),
            json!({ "grant": "g", "expiresAt": 1500.5 }),
            json!({ "grant": "g", "expiresAt": "2000" }),
            json!({ "grant": "g", "expiresAt": 9_007_199_254_740_992_u64 }),
        ] {
            assert_eq!(
                grants.save(&owner("user"), "chat", "r", &admitted(value.clone()), 1000),
                Err(Failure::new("Invalid tool grant.", 503)),
                "{value}"
            );
        }
    }
}
