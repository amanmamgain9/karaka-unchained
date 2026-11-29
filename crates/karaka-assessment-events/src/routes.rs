//! The two routes. (Play This Life: `index.mjs`, its
//! `webServer.register` calls.)
//!
//! - `GET /v1/assessment-work`: the worker's stream, behind the app's
//!   `assessment-work` service token (`docs/service-tokens.md`); refused
//!   (503) while the doorbell isn't listening, so the worker checks on its
//!   own instead.
//! - `GET /karaka/browser/assessments`: a player's stream, from an allowed
//!   origin, behind an events credential, at most ten per player.

use std::sync::Arc;

use http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue, ORIGIN, VARY,
};
use http::{Method, StatusCode};
use karaka_server_auth::ServiceCredentials;
use karaka_server_auth::token::{Purpose, Refusal};
use karaka_webserver::{Response, body};

use crate::{EventsVerifier, Log, Streams};

/// The worker's route.
pub const WORK_PATH: &str = "/v1/assessment-work";
/// The browsers' route.
pub const BROWSER_PATH: &str = "/karaka/browser/assessments";

/// The routes' handlers, over the streams.
pub struct Routes {
    streams: Arc<Streams>,
    origins: Vec<String>,
    verifier: EventsVerifier,
    services: Arc<dyn ServiceCredentials>,
    /// The application whose worker signs the tokens.
    application: String,
    log: Log,
}

fn status(code: StatusCode) -> Response {
    let mut response = Response::new(body::empty());
    *response.status_mut() = code;
    response
}

/// `response` with `headers` set, as `setHeader` before `writeHead`.
fn with(mut response: Response, headers: &HeaderMap) -> Response {
    for (name, value) in headers {
        response.headers_mut().insert(name, value.clone());
    }
    response
}

impl Routes {
    pub fn new(
        streams: Arc<Streams>,
        origins: Vec<String>,
        verifier: EventsVerifier,
        services: Arc<dyn ServiceCredentials>,
        application: String,
        log: Log,
    ) -> Self {
        Self {
            streams,
            origins,
            verifier,
            services,
            application,
            log,
        }
    }

    /// `GET /v1/assessment-work`.
    pub async fn work(&self, method: &Method, request: &HeaderMap) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if method != Method::GET {
            return with(status(StatusCode::METHOD_NOT_ALLOWED), &headers);
        }
        let token = request
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(karaka_server_auth::bearer_token)
            .unwrap_or_default();
        if let Err(refusal) =
            self.services
                .verify(token, &self.application, Purpose::AssessmentWork)
        {
            // One body for every refusal; the code is only logged.
            (self.log)(&format!(
                "Assessment worker's service token refused: {}",
                refusal.code()
            ));
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            let mut response = Response::new(body::full(Refusal::BODY));
            *response.status_mut() = StatusCode::UNAUTHORIZED;
            return with(response, &headers);
        }
        if !self.streams.is_listening() {
            return with(status(StatusCode::SERVICE_UNAVAILABLE), &headers);
        }
        with(self.streams.open_worker(), &headers)
    }

    /// `/karaka/browser/assessments`.
    pub fn browser(&self, method: &Method, request: &HeaderMap) -> Response {
        let origin = request.get(ORIGIN).and_then(|value| value.to_str().ok());
        let Some(origin) = origin.filter(|origin| self.origins.iter().any(|known| known == origin))
        else {
            return status(StatusCode::FORBIDDEN);
        };
        let mut headers = HeaderMap::new();
        if let Ok(origin) = HeaderValue::from_str(origin) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
        headers.insert(VARY, HeaderValue::from_static("Origin"));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if method == Method::OPTIONS {
            headers.insert(
                ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET"),
            );
            headers.insert(
                ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("authorization"),
            );
            return with(status(StatusCode::NO_CONTENT), &headers);
        }
        if method != Method::GET {
            return with(status(StatusCode::METHOD_NOT_ALLOWED), &headers);
        }
        let authorization = request
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok());
        let Some(player) = self.verifier.verify(authorization) else {
            return with(status(StatusCode::UNAUTHORIZED), &headers);
        };
        match self.streams.open_browser(&player) {
            Some(response) => with(response, &headers),
            None => with(status(StatusCode::TOO_MANY_REQUESTS), &headers),
        }
    }
}
