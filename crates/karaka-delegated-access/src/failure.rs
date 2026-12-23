//! What a browser is told when a request fails. (Play This Life:
//! `failure`, `browserError` and `respondFailure` in
//! `karaka/plugins/delegated-access/index.mjs`.)

use http::StatusCode;
use http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue};
use karaka_transport_http::{ATTACHMENT_INVALID, AppError, BodyError};
use karaka_webserver::{Response, body};
use serde_json::json;

use crate::Log;

/// A failure, and the status it carries, if any. One with none is a
/// server failure, 503. (Play This Life: an `Error` with `status`, and
/// `code` when the application gave one.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: Option<u16>,
    pub code: Option<String>,
    pub message: String,
}

impl Failure {
    /// (Play This Life: `failure(message, status)`.)
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            status: Some(status),
            code: None,
            message: message.into(),
        }
    }

    /// A failure with no status: 503 to the browser, its message logged
    /// only.
    pub fn server(message: impl Into<String>) -> Self {
        Self {
            status: None,
            code: None,
            message: message.into(),
        }
    }

    /// The status, the code and the message the browser sees, logging a
    /// server failure. (Play This Life: `browserError`.)
    pub fn exposed(&self, operation: &str, log: &Log) -> (u16, String, String) {
        let status = self.status.unwrap_or(503);
        if status >= 500 {
            // Play This Life logs the stack's frames; here the message.
            log(&format!(
                "Karaka browser {operation} failed. {}",
                self.message
            ));
        }
        let code = self.code.clone().unwrap_or_else(|| {
            match status {
                401 | 403 => "gateway/forbidden",
                _ if status < 500 => "gateway/bad-request",
                _ => "assistant_unavailable",
            }
            .to_owned()
        });
        let message = if status < 500 {
            self.message.clone()
        } else {
            "The assistant is temporarily unavailable.".to_owned()
        };
        (status, code, message)
    }

    /// The JSON failure response, over `headers` already set. (Play This
    /// Life: `respondFailure`.)
    pub fn respond(&self, operation: &str, log: &Log, headers: HeaderMap) -> Response {
        let (status, code, message) = self.exposed(operation, log);
        let body = json!({
            "ok": false,
            "error": { "code": code, "message": message, "details": {} },
        });
        let mut response = Response::new(body::full(body.to_string()));
        *response.status_mut() =
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        *response.headers_mut() = headers;
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

/// An operation's failure carries its code but no status, as Karaka's
/// errors do, so the browser sees 503 with that code. A request that doesn't
/// parse and an image that can't be used are the exceptions, 400s, the
/// second with a message the user reads. (Karaka's own.)
impl From<AppError> for Failure {
    fn from(error: AppError) -> Self {
        let status = match error.code.as_deref() {
            Some("BAD_REQUEST") => return Self::new("Invalid chat request.", 400),
            Some(ATTACHMENT_INVALID) => Some(400),
            _ => None,
        };
        Self {
            status,
            code: error.code,
            message: error.message,
        }
    }
}

/// (Play This Life: `readJson`'s failures, and the two about photos,
/// Karaka's own.)
impl From<BodyError> for Failure {
    fn from(error: BodyError) -> Self {
        let shown = error.shown();
        let shown = shown.as_deref();
        match error {
            BodyError::Broken(message) => Self::server(message),
            BodyError::NotJson(_) => Self::new("Invalid JSON.", 400),
            BodyError::TooLarge(_) | BodyError::TooLargeWithPhotos(_) => {
                Self::new(shown.unwrap_or("Request is too large."), 413)
            }
            BodyError::TooSlow => Self::new(shown.unwrap_or("Request is too slow."), 408),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_failure_is_exposed_as_play_this_life_exposes_it() {
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = Arc::clone(&lines);
        let log: Log = Arc::new(move |line: &str| heard.lock().unwrap().push(line.to_owned()));
        let exposed = |failure: Failure| failure.exposed("chat", &log);
        assert_eq!(
            exposed(Failure::new("Invalid browser credential.", 401)),
            (
                401,
                "gateway/forbidden".into(),
                "Invalid browser credential.".into()
            )
        );
        assert_eq!(
            exposed(Failure::new("Chat access is forbidden.", 403)).1,
            "gateway/forbidden"
        );
        assert_eq!(
            exposed(Failure::new("Expected JSON.", 415)),
            (415, "gateway/bad-request".into(), "Expected JSON.".into())
        );
        assert!(lines.lock().unwrap().is_empty());
        assert_eq!(
            exposed(Failure::from(AppError::coded(
                "session/conflict",
                "Chat already uses another Agent preset"
            ))),
            (
                503,
                "session/conflict".into(),
                "The assistant is temporarily unavailable.".into()
            )
        );
        assert_eq!(
            exposed(Failure::server("boom")),
            (
                503,
                "assistant_unavailable".into(),
                "The assistant is temporarily unavailable.".into()
            )
        );
        assert_eq!(
            exposed(Failure::from(AppError::coded(
                ATTACHMENT_INVALID,
                "A message can have at most 20 images."
            ))),
            (
                400,
                "session/attachment-invalid".into(),
                "A message can have at most 20 images.".into()
            )
        );
        let mut coded = Failure::new("No.", 403);
        coded.code = Some("access/denied".into());
        assert_eq!(exposed(coded).1, "access/denied");
        assert_eq!(
            *lines.lock().unwrap(),
            [
                "Karaka browser chat failed. Chat already uses another Agent preset",
                "Karaka browser chat failed. boom"
            ]
        );
    }
}
