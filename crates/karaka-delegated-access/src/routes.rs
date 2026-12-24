//! The routes: the probe, and the two browser methods admission gates.
//! (Play This Life: `apply`'s `webServer.register` calls,
//! `readBrowserRequest` and `handleAdmission`.)

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue, ORIGIN, VARY,
};
use http::{Method, Request, StatusCode};
use karaka_agent::Agents;
use karaka_browser_auth::{BrowserAuthentication, BrowserCaller};
use karaka_identity::KarakaIdentity;
use karaka_server_auth::ServiceCredentials;
use karaka_server_auth::token::{Purpose, Refusal};
use karaka_session::SessionId;
use karaka_session::SessionStore;
use karaka_session_persistence::SessionPersistence;
use karaka_transport_http::{
    Address, ApplicationChats, CheckedContent, Content, Hub, RequestBody, Room,
};
use karaka_webserver::{Response, body};
use serde_json::{Value, json};

use crate::admission::{Admission, now_ms};
use crate::failure::Failure;
use crate::grants::Grants;
use crate::{DelegatedAccessConfig, Log};

/// The probe's path.
pub const PROBE_PATH: &str = "/v1/delegated-access";
/// The health check's path.
pub const HEALTH_PATH: &str = "/v1/health";
/// The id the health check looks up. (`"karaka-health-check"`.)
pub const HEALTH_SESSION: &str = "karaka-health-check";
/// The browser methods admission gates, each at `/karaka/browser/<method>`.
pub const ADMITTED_METHODS: [&str; 2] = ["applicationCreate", "applicationPrompt"];
/// The largest browser body, its photos not counted: the app's admission
/// limit, since a chat's first message carries the account snapshot.
/// (`BODY_LIMIT`.)
pub const BODY_LIMIT: usize = 256_000;
/// What the probe answers. (`protocol`.)
pub const PROTOCOL: &str = "play-this-life-delegated-v2";

/// A browser request that passed the checks: its credential, who it
/// names, and its JSON body.
pub struct BrowserRequest {
    pub token: String,
    pub caller: BrowserCaller,
    pub body: Value,
    /// The large body's place in memory. Goes with its photos.
    pub room: Room,
}

/// The routes' handlers.
pub struct Routes {
    pub config: DelegatedAccessConfig,
    pub admission: Admission,
    pub grants: Arc<Grants>,
    pub chats: Arc<ApplicationChats>,
    pub browser: Arc<BrowserAuthentication>,
    pub services: Arc<dyn ServiceCredentials>,
    /// The session storage the health check asks.
    pub persistence: Arc<dyn SessionPersistence>,
    /// The browser chat's: the live fan-out, the agents it steers, the
    /// sessions it reads, the owners it checks, its preset, and the chats
    /// a chat request opened.
    pub hub: Arc<Hub>,
    pub agents: Arc<dyn Agents>,
    pub store: Arc<SessionStore>,
    pub identity: Arc<KarakaIdentity>,
    pub chat_agent: String,
    pub opened: Mutex<HashSet<SessionId>>,
    /// The interactions held for the browser.
    pub interactions: Arc<crate::interactions::Interactions>,
    pub log: Log,
}

fn empty(status: StatusCode, headers: HeaderMap) -> Response {
    let mut response = Response::new(body::empty());
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

fn json_response(value: &Value, headers: HeaderMap) -> Response {
    let mut response = Response::new(body::full(value.to_string()));
    *response.headers_mut() = headers;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

impl Routes {
    /// `None` when the application's service token for `purpose` is
    /// good; else the contract's one 401 response, its code logged as
    /// `what`'s.
    fn refused(
        &self,
        request: &HeaderMap,
        purpose: Purpose,
        what: &str,
        headers: &HeaderMap,
    ) -> Option<Response> {
        let token = request
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(karaka_server_auth::bearer_token)
            .unwrap_or_default();
        let refusal = self
            .services
            .verify(token, &self.config.application_id, purpose)
            .err()?;
        (self.log)(&format!(
            "{what}'s service token refused: {}",
            refusal.code()
        ));
        let mut response = Response::new(body::full(Refusal::BODY));
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        *response.headers_mut() = headers.clone();
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Some(response)
    }

    /// `GET /v1/delegated-access`: whether the application's
    /// `delegated-access` token opens it.
    pub fn probe(&self, method: &Method, request: &HeaderMap) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if method != Method::GET {
            return empty(StatusCode::METHOD_NOT_ALLOWED, headers);
        }
        if let Some(refused) = self.refused(
            request,
            Purpose::DelegatedAccess,
            "Delegated access probe",
            &headers,
        ) {
            return refused;
        }
        json_response(&json!({ "protocol": PROTOCOL }), headers)
    }

    /// `GET /v1/health`, behind the application's `health` token: whether
    /// session storage answers, `{"ready":true}`, else 503
    /// `{"ready":false}`. (Play This Life: the `/v1/health` route, its
    /// `sessionPersistence.stat("karaka-health-check")`.)
    pub async fn health(&self, method: &Method, request: &HeaderMap) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if method != Method::GET {
            return empty(StatusCode::METHOD_NOT_ALLOWED, headers);
        }
        if let Some(refused) = self.refused(request, Purpose::Health, "Health check", &headers) {
            return refused;
        }
        let ready = self
            .persistence
            .stat(&SessionId::new(HEALTH_SESSION))
            .await
            .is_ok();
        let mut response = json_response(&json!({ "ready": ready }), headers);
        if !ready {
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        }
        response
    }

    /// The origin, CORS, method, JSON body and browser credential; `None`
    /// once a preflight is answered. (Play This Life:
    /// `readBrowserRequest`.) The CORS headers set before a failure stay on
    /// its response. `photos` allows a prompt's on top of [`BODY_LIMIT`].
    pub(crate) async fn read_browser_request<B>(
        &self,
        request: Request<B>,
        headers: &mut HeaderMap,
        photos: bool,
    ) -> Result<Option<BrowserRequest>, Failure>
    where
        B: http_body::Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let origin = request
            .headers()
            .get(ORIGIN)
            .and_then(|value| value.to_str().ok())
            .filter(|origin| self.config.origins.iter().any(|known| known == origin))
            .ok_or_else(|| Failure::new("Browser origin is forbidden.", 403))?;
        if let Ok(origin) = HeaderValue::from_str(origin) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
        headers.insert(VARY, HeaderValue::from_static("Origin"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if request.method() == Method::OPTIONS {
            headers.insert(
                ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("POST"),
            );
            headers.insert(
                ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("authorization,content-type"),
            );
            headers.insert("access-control-max-age", HeaderValue::from_static("7200"));
            return Ok(None);
        }
        if request.method() != Method::POST {
            return Err(Failure::new("POST required.", 405));
        }
        let json = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
        if !json {
            return Err(Failure::new("Expected JSON.", 415));
        }
        let token = request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(karaka_server_auth::bearer_token)
            .map(str::to_owned);
        let caller = token
            .as_deref()
            .and_then(|token| self.browser.authenticate(token));
        let (Some(token), Some(caller)) = (token, caller) else {
            return Err(Failure::new("Invalid browser credential.", 401));
        };
        let RequestBody { value: body, room } = self
            .chats
            .read_body(request.into_body(), BODY_LIMIT, photos)
            .await?;
        Ok(Some(BrowserRequest {
            token,
            caller,
            body,
            room,
        }))
    }

    /// `POST /karaka/browser/applicationCreate` and `…/applicationPrompt`:
    /// the application admits the request first; a prompt's grant is kept
    /// for its tool calls. (Play This Life: `handleAdmission`.)
    pub async fn admitted<B>(&self, method: &str, request: Request<B>) -> Response
    where
        B: http_body::Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let mut headers = HeaderMap::new();
        match self.admit_and_run(method, request, &mut headers).await {
            Ok(None) => empty(StatusCode::NO_CONTENT, headers),
            Ok(Some(value)) => json_response(&json!({ "ok": true, "value": value }), headers),
            Err(failure) => failure.respond(method, &self.log, headers),
        }
    }

    async fn admit_and_run<B>(
        &self,
        method: &str,
        request: Request<B>,
        headers: &mut HeaderMap,
    ) -> Result<Option<Value>, Failure>
    where
        B: http_body::Body<Data = Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let prompt = method == "applicationPrompt";
        let Some(BrowserRequest {
            token,
            caller,
            mut body,
            room,
        }) = self.read_browser_request(request, headers, prompt).await?
        else {
            return Ok(None);
        };
        // The application admits the photos' facts, once they are checked.
        let content = if prompt {
            let content = body.get_mut("content").map(Value::take);
            let content = self
                .checked_content(content.unwrap_or_default(), room)
                .await?;
            body["content"] = content.facts();
            Some(content)
        } else {
            None
        };
        let admitted = self.admission.admit(&token, &caller, method, &body).await?;
        // The application validated the rest of the body; one Karaka can't
        // read is refused as its admission refuses one.
        let invalid = || Failure::new("Invalid chat request.", 400);
        let text = |key: &str| {
            let text = body.get(key).and_then(Value::as_str);
            text.filter(|text| !text.is_empty()).ok_or_else(invalid)
        };
        let chat_id = text("chatId")?;
        let address = Address::new(SessionId::new(chat_id), caller.owner.clone());
        let value = if let Some(content) = content {
            let request_id = text("requestId")?;
            self.grants
                .save(&caller.owner, chat_id, request_id, &admitted, now_ms())?;
            self.chats.prompt(&address, request_id, &content).await?
        } else {
            self.chats.create(&address, text("agentId")?).await?
        };
        Ok(Some(value))
    }

    /// A prompt's `content`, its photos checked, before the application is
    /// asked to admit it.
    pub(crate) async fn checked_content(
        &self,
        content: Value,
        room: Room,
    ) -> Result<CheckedContent, Failure> {
        let parts = Content::parse_list(content)?;
        Ok(self.chats.check_content(parts, room).await?)
    }
}
