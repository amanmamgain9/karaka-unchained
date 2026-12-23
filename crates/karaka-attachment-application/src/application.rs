//! The two calls, `imageLookup` and `imageRead`, and what each answer means.
//!
//! A failure's message never has the token, the grant or the URL: it reaches
//! the logs, and a failed turn's record.

use std::sync::Arc;
use std::time::Duration;

use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, AttachmentFuture, Attachments, ImageBytes, ImageLimits,
    ImageMediaType, ImageRef,
};
use karaka_server_auth::token::Purpose;
use karaka_server_auth::{ChatAuthority, ServiceCredentials};
use reqwest::{Response, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::config::AttachmentApplicationConfig;

/// The message when no grant of the chat is good any more, as delegated
/// access has one for an application's tools.
pub const NO_GRANT: &str = "This chat no longer has access to its images. Send a new message.";

/// How long connecting may take, within the whole call's timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest answer to a lookup: a reference takes a few hundred bytes.
const MAX_LOOKUP_BYTES: u64 = 256 * 1024;

/// Takes one line of the log.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The application's photos. See the crate docs.
pub struct ApplicationAttachments {
    log: Log,
    config: AttachmentApplicationConfig,
    client: reqwest::Client,
    services: Arc<dyn ServiceCredentials>,
    authority: Arc<dyn ChatAuthority>,
}

/// What a lookup answers.
#[derive(Deserialize)]
struct Looked {
    images: Vec<ImageRef>,
}

impl ApplicationAttachments {
    /// # Errors
    ///
    /// The HTTP client couldn't be built.
    pub fn new(
        config: AttachmentApplicationConfig,
        services: Arc<dyn ServiceCredentials>,
        authority: Arc<dyn ChatAuthority>,
    ) -> Result<Self, String> {
        // A redirect would take the token elsewhere, so none is followed.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(config.timeout)
            .build()
            .map_err(|error| format!("couldn't build the image client: {error}"))?;
        Ok(Self {
            log: Arc::new(|_| {}),
            config,
            client,
            services,
            authority,
        })
    }

    /// Sends a line to `log` for each photo that couldn't be read, since the
    /// chat goes on without it. Without this they go nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }

    async fn lookup_images(
        &self,
        session_id: &str,
        ids: &[String],
    ) -> Result<Vec<ImageRef>, AttachmentError> {
        let limits = &self.config.limits;
        let body = json!({
            "chatId": session_id,
            "ids": ids,
            "limits": { "maxBytes": limits.max_image_bytes,
                        "maxDimension": limits.max_image_dimension },
        });
        let response = self.call(session_id, "imageLookup", body).await?;
        let answer = read_body(response, MAX_LOOKUP_BYTES)
            .await?
            .ok_or_else(|| failed("the application's answer to an image lookup is too large"))?;
        let Looked { mut images } = serde_json::from_slice(&answer)
            .map_err(|_| failed("the application answered an image lookup with something else"))?;
        if !images.iter().map(|image| &image.attachment_id).eq(ids) {
            return Err(failed(
                "the application answered an image lookup with other images than it was asked for",
            ));
        }
        // The log keeps a reference for good and browsers read it, so only
        // the contract's fields go in.
        for image in &mut images {
            image.original_dimensions = None;
            image.extra = Map::new();
        }
        Ok(images)
    }

    async fn read_image(
        &self,
        session_id: &str,
        image: &ImageRef,
    ) -> Result<ImageBytes, AttachmentError> {
        let body = json!({ "chatId": session_id, "id": image.attachment_id });
        let response = self.call(session_id, "imageRead", body).await?;
        let corrupt =
            |message: &str| AttachmentError::new(AttachmentErrorKind::Corrupt, message.to_owned());
        let data = read_body(response, self.config.limits.max_image_bytes)
            .await?
            .ok_or_else(|| corrupt("the application sent more bytes than an image may have"))?;
        // The application's own word for the type may be wrong, and a
        // provider refuses an image that isn't what it is told.
        let media_type = ImageMediaType::detect(&data)
            .ok_or_else(|| corrupt("the application sent something other than an image"))?;
        Ok(ImageBytes { media_type, data })
    }

    /// Sends one call for the chat `session_id`, and gives back a 200.
    async fn call(
        &self,
        session_id: &str,
        method: &str,
        body: Value,
    ) -> Result<Response, AttachmentError> {
        let token = self.token(session_id).await?;
        let response = self
            .client
            .post(self.config.url.clone())
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(json!({ "method": method, "body": body }).to_string())
            .send()
            .await
            .map_err(|error| disconnected(&error))?;
        check_status(response.status())?;
        Ok(response)
    }

    /// A `tools` token with the chat's grant: fresh for every call, since
    /// the application refuses one it has seen.
    async fn token(&self, session_id: &str) -> Result<String, AttachmentError> {
        let authority = self
            .authority
            .chat_authority(session_id)
            .await
            .map_err(|error| unavailable(format!("couldn't tell whose chat it is: {error}")))?
            .ok_or_else(|| failed(NO_GRANT))?;
        let application = &self.config.application_id;
        if authority.application_id != *application {
            return Err(failed("the chat is another application's"));
        }
        self.services
            .sign(application, Purpose::Tools, Some(&authority.grant))
            .map_err(failed)
    }
}

impl Attachments for ApplicationAttachments {
    fn limits(&self) -> ImageLimits {
        self.config.limits
    }

    fn lookup<'a>(
        &'a self,
        session_id: &'a str,
        ids: &'a [String],
    ) -> AttachmentFuture<'a, Vec<ImageRef>> {
        Box::pin(self.lookup_images(session_id, ids))
    }

    fn read<'a>(
        &'a self,
        session_id: &'a str,
        image: &'a ImageRef,
    ) -> AttachmentFuture<'a, ImageBytes> {
        Box::pin(async move {
            let read = self.read_image(session_id, image).await;
            if let Err(error) = &read
                && !error.is_gone()
            {
                let id = &image.attachment_id;
                (self.log)(&format!("couldn't read image \"{id}\": {error}"));
            }
            read
        })
    }
}

/// `Ok` for a 200 alone.
fn check_status(status: StatusCode) -> Result<(), AttachmentError> {
    match status.as_u16() {
        200 => Ok(()),
        404 | 410 => Err(AttachmentError::new(
            AttachmentErrorKind::NotFound,
            "the application no longer has the image",
        )),
        code @ (408 | 425 | 429 | 500..=599) => Err(unavailable(format!(
            "the application can't answer for images right now ({code})"
        ))),
        code => Err(failed(format!(
            "the application refused an image request ({code})"
        ))),
    }
}

/// The whole body, or `None` as soon as it passes `limit`.
async fn read_body(mut response: Response, limit: u64) -> Result<Option<Vec<u8>>, AttachmentError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| disconnected(&error))?
    {
        if (body.len() + chunk.len()) as u64 > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// A call that got no whole answer. reqwest's own message names the URL.
fn disconnected(error: &reqwest::Error) -> AttachmentError {
    unavailable(if error.is_timeout() {
        "the application took too long to answer for an image"
    } else if error.is_connect() {
        "couldn't connect to the application for an image"
    } else {
        "the connection to the application broke while asking for an image"
    })
}

fn unavailable(message: impl Into<String>) -> AttachmentError {
    AttachmentError::new(AttachmentErrorKind::Unavailable, message)
}

fn failed(message: impl Into<String>) -> AttachmentError {
    AttachmentError::new(AttachmentErrorKind::ReadFailed, message)
}
