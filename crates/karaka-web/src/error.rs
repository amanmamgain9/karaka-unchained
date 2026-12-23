//! [`WebError`], and the codes dsh's web packages give it. (dsh:
//! `WebError` in `web/src/types.ts`, a `HarnessError`.)

use std::error::Error;
use std::fmt;
use std::sync::Arc;

/// No provider of the kind is registered and usable.
pub const WEB_PROVIDER_UNAVAILABLE: &str = "WEB_PROVIDER_UNAVAILABLE";
/// The configured provider id isn't registered.
pub const WEB_PROVIDER_CONFIGURED_MISSING: &str = "WEB_PROVIDER_CONFIGURED_MISSING";
/// The configured provider is registered, but not usable now.
pub const WEB_PROVIDER_CONFIGURED_UNAVAILABLE: &str = "WEB_PROVIDER_CONFIGURED_UNAVAILABLE";
/// No provider is configured and more than one is usable.
pub const WEB_PROVIDER_AMBIGUOUS: &str = "WEB_PROVIDER_AMBIGUOUS";
/// A provider id is already registered for its kind.
pub const WEB_DUPLICATE_PROVIDER: &str = "WEB_DUPLICATE_PROVIDER";
/// The caller cancelled.
pub const WEB_ABORTED: &str = "WEB_ABORTED";
/// The provider failed.
pub const WEB_PROVIDER_ERROR: &str = "WEB_PROVIDER_ERROR";
/// The provider has no credential to send.
pub const WEB_PROVIDER_CREDENTIAL_MISSING: &str = "WEB_PROVIDER_CREDENTIAL_MISSING";
/// Fetch: the URL doesn't parse, or isn't HTTP(S).
pub const WEB_INVALID_URL: &str = "WEB_INVALID_URL";
/// Fetch: the destination isn't a public address.
pub const WEB_BLOCKED_URL: &str = "WEB_BLOCKED_URL";
/// Fetch: a redirect the provider refuses to follow.
pub const WEB_REDIRECT_BLOCKED: &str = "WEB_REDIRECT_BLOCKED";
/// Fetch: the body is over the provider's size limit.
pub const WEB_FETCH_TOO_LARGE: &str = "WEB_FETCH_TOO_LARGE";
/// Fetch: the provider's own time limit ran out.
pub const WEB_FETCH_TIMEOUT: &str = "WEB_FETCH_TIMEOUT";
/// Fetch: a content type the provider can't represent.
pub const WEB_UNSUPPORTED_CONTENT_TYPE: &str = "WEB_UNSUPPORTED_CONTENT_TYPE";

/// Why a cause failed, shared so errors stay cheap to clone.
pub type Cause = Arc<dyn Error + Send + Sync>;

/// A web failure: a code to route on, a message, and what caused it, if
/// anything. The code is an open string: providers add their own, and
/// callers must accept codes they don't know. The constants in this crate
/// are the ones dsh's web packages use. The tools report the code in
/// their error's structured details. (dsh: `WebError`.)
#[derive(Clone)]
pub struct WebError {
    code: String,
    message: String,
    cause: Option<Cause>,
}

impl WebError {
    /// dsh's `name` for these errors.
    pub const NAME: &'static str = "WebError";

    /// dsh's argument order: the message, then the code.
    pub fn new(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            cause: None,
        }
    }

    /// The same error, caused by `cause`. (dsh: `{ cause }`.)
    #[must_use]
    pub fn caused_by(mut self, cause: Cause) -> Self {
        self.cause = Some(cause);
        self
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn cause(&self) -> Option<&Cause> {
        self.cause.as_ref()
    }
}

impl fmt::Debug for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebError")
            .field("code", &self.code)
            .field("message", &self.message)
            .field("cause", &self.cause.as_ref().map(ToString::to_string))
            .finish()
    }
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for WebError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause
            .as_deref()
            .map(|cause| cause as &(dyn Error + 'static))
    }
}
