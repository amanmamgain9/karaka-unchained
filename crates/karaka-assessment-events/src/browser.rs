//! The events credential a browser opens its stream with: the app's
//! browser key, with an audience of its own, so a chat route refuses it.
//! (Play This Life: `index.mjs`, `browserVerifier`.)

use std::time::{SystemTime, UNIX_EPOCH};

use karaka_browser_auth::{Algorithm, JwtCheck, VerificationKey};
use serde_json::Value;

use crate::AssessmentEventsConfig;

/// The longest an events credential lives, from its `iat`. (`maxTokenAge:
/// 1800`.)
pub const MAX_TOKEN_AGE_SECONDS: u64 = 1800;

/// Verifies events credentials.
pub struct EventsVerifier {
    key: Option<VerificationKey>,
    application_id: String,
    tenant_id: String,
    issuer: String,
    audience: String,
    key_id: String,
}

impl EventsVerifier {
    /// The verifier, with `public_key`, the SPKI PEM in
    /// `KARAKA_BROWSER_PUBLIC_KEY` with each `\n` written out turned back
    /// into a newline. With no key, nothing verifies.
    ///
    /// # Errors
    ///
    /// A key that doesn't import, which fails the start as the plugin's
    /// `createPublicKey` does.
    pub fn new(config: &AssessmentEventsConfig, public_key: Option<&str>) -> Result<Self, String> {
        let key = match public_key.filter(|pem| !pem.is_empty()) {
            Some(pem) => Some(
                VerificationKey::import(&pem.replace("\\n", "\n"), Algorithm::Es256)
                    .map_err(|error| format!("KARAKA_BROWSER_PUBLIC_KEY: {error}"))?,
            ),
            None => None,
        };
        Ok(Self {
            key,
            application_id: config.application_id.clone(),
            tenant_id: config.tenant_id.clone(),
            issuer: config.issuer.clone(),
            audience: format!("{}:events", config.audience),
            key_id: config.key_id.clone(),
        })
    }

    /// The user an `Authorization` header's events credential names, or
    /// `None`.
    pub fn verify(&self, authorization: Option<&str>) -> Option<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.verify_at(authorization, now)
    }

    /// As [`verify`](Self::verify), at `now` seconds since the epoch.
    pub fn verify_at(&self, authorization: Option<&str>, now: u64) -> Option<String> {
        let token = karaka_server_auth::bearer_token(authorization?)?;
        let key = self.key.as_ref()?;
        let (header, claims) = key
            .verify(
                token,
                &JwtCheck {
                    issuer: &self.issuer,
                    audience: &self.audience,
                    required: &["iat", "exp"],
                    max_token_age_seconds: MAX_TOKEN_AGE_SECONDS,
                    now,
                },
            )
            .ok()?;
        let text = |map: &serde_json::Map<String, Value>, key: &str| {
            map.get(key).and_then(Value::as_str).map(str::to_owned)
        };
        if text(&header, "kid").as_deref() != Some(self.key_id.as_str())
            || text(&claims, "applicationId").as_deref() != Some(self.application_id.as_str())
            || text(&claims, "tenantId").as_deref() != Some(self.tenant_id.as_str())
        {
            return None;
        }
        // Any string, as the plugin's `typeof … === "string"`.
        text(&claims, "userId")
    }
}

impl std::fmt::Debug for EventsVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventsVerifier")
            .field("audience", &self.audience)
            .field("key_id", &self.key_id)
            .field("key", &self.key.is_some())
            .finish_non_exhaustive()
    }
}
