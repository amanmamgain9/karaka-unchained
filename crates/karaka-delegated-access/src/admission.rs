//! The admission call: the application checks a browser's whole request
//! and reserves the message before any inference. (Play This Life:
//! `admit` and `authorizeCallback(…, "admission")` in
//! `karaka/plugins/delegated-access/index.mjs`, answered by
//! `app/api/agent/admission/route.ts`.)
//!
//! On the contract (`docs/service-tokens.md`, "Play This Life's flows"):
//! the `admission` service token in `Authorization`, the browser's own
//! credential moved to `X-Karaka-User-Credential`. The answer is
//! `{ owner }`, and for a prompt also `grant` with `expiresAt`
//! (milliseconds): Play This Life's answer, its `toolCredential` renamed.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use karaka_browser_auth::BrowserCaller;
use karaka_identity::ApplicationOwner;
use karaka_server_auth::ServiceCredentials;
use karaka_server_auth::token::Purpose;
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::failure::Failure;

/// How long the application may take. (`AbortSignal.timeout(15000)`.)
const TIMEOUT: Duration = Duration::from_secs(15);

/// The header the browser's credential travels in.
pub const USER_CREDENTIAL_HEADER: &str = "x-karaka-user-credential";

/// Milliseconds since the epoch, as `Date.now()`.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The application's admission endpoint, and how Karaka signs to it.
pub struct Admission {
    url: Url,
    application: String,
    client: reqwest::Client,
    services: Arc<dyn ServiceCredentials>,
}

impl Admission {
    /// # Errors
    ///
    /// The HTTP client couldn't be built.
    pub fn new(
        url: Url,
        application: String,
        services: Arc<dyn ServiceCredentials>,
    ) -> Result<Self, String> {
        // No redirect is followed (`redirect: "error"`).
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| format!("couldn't build the admission client: {error}"))?;
        Ok(Self {
            url,
            application,
            client,
            services,
        })
    }

    /// Asks the application to admit `method` with `body` for the browser
    /// holding `credential`, verified as `caller`; the admission's answer.
    ///
    /// # Errors
    ///
    /// Another application's caller (`Tool application mismatch.`, 403);
    /// the application's refusal, with its status, `error` (else `Chat
    /// access denied.`) and `code`; an owner other than the caller's
    /// (`Admission identity mismatch.`, 403); a credential that expired
    /// meanwhile (`Browser credential expired.`, 401); otherwise a server
    /// failure: signing, the request, a redirect, or an answer that isn't
    /// JSON.
    pub async fn admit(
        &self,
        credential: &str,
        caller: &BrowserCaller,
        method: &str,
        body: &Value,
    ) -> Result<Map<String, Value>, Failure> {
        let application = caller.owner.application_id.as_str();
        if application != self.application {
            return Err(Failure::new("Tool application mismatch.", 403));
        }
        let token = self
            .services
            .sign(application, Purpose::Admission, None)
            .map_err(Failure::server)?;
        let response = self
            .client
            .post(self.url.clone())
            .header("authorization", format!("Bearer {token}"))
            .header(USER_CREDENTIAL_HEADER, format!("Bearer {credential}"))
            .header("content-type", "application/json")
            .body(json!({ "method": method, "body": body }).to_string())
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|error| Failure::server(format!("admission failed: {error}")))?;
        let status = response.status();
        if status.is_redirection() {
            return Err(Failure::server("admission redirected"));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| Failure::server(format!("admission failed: {error}")))?;
        let admitted: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Failure::server("admission answered with no JSON"))?;
        let admitted = match admitted {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        if !status.is_success() {
            let message = match admitted.get("error") {
                Some(Value::String(message)) => message.clone(),
                _ => "Chat access denied.".to_owned(),
            };
            let mut failure = Failure::new(message, status.as_u16());
            if let Some(Value::String(code)) = admitted.get("code") {
                failure.code = Some(code.clone());
            }
            return Err(failure);
        }
        if !same_owner(admitted.get("owner"), &caller.owner) {
            return Err(Failure::new("Admission identity mismatch.", 403));
        }
        if caller.expires_at <= now_ms() {
            return Err(Failure::new("Browser credential expired.", 401));
        }
        Ok(admitted)
    }
}

/// (Play This Life: `sameOwner`, the three ids compared as given.)
fn same_owner(admitted: Option<&Value>, owner: &ApplicationOwner) -> bool {
    let field = |key: &str| {
        admitted
            .and_then(|owner| owner.get(key))
            .and_then(Value::as_str)
    };
    field("applicationId") == Some(owner.application_id.as_str())
        && field("tenantId") == Some(owner.tenant_id.as_str())
        && field("userId") == Some(owner.user_id.as_str())
}
