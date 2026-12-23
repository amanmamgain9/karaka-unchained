//! The two requests, `PUT` and `GET` of one object, and what each answer
//! means.
//!
//! A failure's message has S3's error code, but never a key, a signature or
//! the URL: it reaches the logs, and a failed turn's record.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use karaka_attachment::{
    AttachmentBackup, AttachmentError, AttachmentErrorKind, AttachmentFuture, ImageMediaType,
};
use karaka_credentials::{CredentialRef, Credentials};
use reqwest::header::HeaderValue;
use reqwest::{Method, Response, StatusCode, Url};

use crate::config::{AttachmentS3Config, is_object_path};
use crate::signature::{self, AccessKeys, authorization, encode_path, sha256_hex};

/// How long connecting may take, within the whole call's timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The most read of an error's body. S3's take a few hundred bytes.
const MAX_ERROR_BYTES: usize = 64 * 1024;

/// Tells the time a request is signed with.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Photos in one bucket of an S3 store. See the crate docs.
pub struct S3Backup {
    config: AttachmentS3Config,
    client: reqwest::Client,
    credentials: Arc<dyn Credentials>,
    clock: Clock,
}

/// Shows the config, which only names the keys.
impl fmt::Debug for S3Backup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Backup")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl S3Backup {
    /// # Errors
    ///
    /// The HTTP client couldn't be built.
    pub fn new(
        config: AttachmentS3Config,
        credentials: Arc<dyn Credentials>,
    ) -> Result<Self, String> {
        // A signature is for one address, so no redirect is followed.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(config.timeout)
            .build()
            .map_err(|error| format!("couldn't build the photo store's client: {error}"))?;
        Ok(Self {
            config,
            client,
            credentials,
            clock: Arc::new(SystemTime::now),
        })
    }

    /// Tells the time by `clock` instead of the system's; for tests.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    async fn put_object(
        &self,
        key: &str,
        media_type: ImageMediaType,
        data: &[u8],
    ) -> Result<(), AttachmentError> {
        self.send(Method::PUT, key, Some(media_type), data).await?;
        Ok(())
    }

    async fn get_object(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, AttachmentError> {
        let mut response = self.send(Method::GET, key, None, &[]).await?;
        let too_large = || {
            AttachmentError::new(
                AttachmentErrorKind::Corrupt,
                "the photo store sent more bytes than the photo may have",
            )
        };
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes)
        {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| disconnected(&error))?
        {
            if (body.len() + chunk.len()) as u64 > max_bytes {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Signs and sends one request, and gives back a 200.
    async fn send(
        &self,
        method: Method,
        key: &str,
        media_type: Option<ImageMediaType>,
        body: &[u8],
    ) -> Result<Response, AttachmentError> {
        let url = self.object_url(key)?;
        let host = host(&url);
        let payload_hash = sha256_hex(body);
        let keys = self.access_keys().await?;
        let timestamp = signature::timestamp((self.clock)());

        // In alphabetical order, as they are signed.
        let mut headers = Vec::new();
        if let Some(media_type) = media_type {
            headers.push(("content-type", media_type.as_str()));
        }
        headers.push(("host", host.as_str()));
        headers.push(("x-amz-content-sha256", payload_hash.as_str()));
        headers.push(("x-amz-date", timestamp.as_str()));
        let authorization = authorization(
            &keys,
            &self.config.region,
            &timestamp,
            &signature::Request {
                method: method.as_str(),
                path: url.path(),
                headers: &headers,
                payload_hash: &payload_hash,
            },
        );
        let mut authorization = HeaderValue::from_str(&authorization).map_err(|_| {
            failed(format!(
                "the credential {} isn't an access key's id",
                self.config.access_key_id
            ))
        })?;
        authorization.set_sensitive(true);

        let mut request = self
            .client
            .request(method.clone(), url.clone())
            .header("authorization", authorization);
        // The client sends `host` itself, as `:authority` over HTTP/2.
        for (name, value) in headers.into_iter().filter(|(name, _)| *name != "host") {
            request = request.header(name, value);
        }
        if method == Method::PUT {
            // Its length goes out as `content-length`.
            request = request.body(body.to_vec());
        }
        let response = request.send().await.map_err(|error| disconnected(&error))?;
        if response.status() == StatusCode::OK {
            return Ok(response);
        }
        Err(refusal(&method, response).await)
    }

    /// `<endpoint>/<bucket>/<prefix>/<key>`.
    fn object_url(&self, key: &str) -> Result<Url, AttachmentError> {
        if !is_object_path(key) {
            return Err(AttachmentError::new(
                AttachmentErrorKind::InvalidRef,
                "a photo's key can't have an empty, \".\" or \"..\" segment",
            ));
        }
        let config = &self.config;
        let mut path = format!(
            "{}/{}",
            config.endpoint.path().trim_end_matches('/'),
            config.bucket
        );
        for part in [config.prefix.as_str(), key] {
            if !part.is_empty() {
                path.push('/');
                path.push_str(part);
            }
        }
        let mut url = config.endpoint.clone();
        url.set_path(&encode_path(&path));
        Ok(url)
    }

    async fn access_keys(&self) -> Result<AccessKeys, AttachmentError> {
        Ok(AccessKeys {
            id: self.resolve(&self.config.access_key_id).await?,
            secret: self.resolve(&self.config.secret_access_key).await?,
        })
    }

    async fn resolve(&self, reference: &CredentialRef) -> Result<String, AttachmentError> {
        match self.credentials.resolve(reference).await {
            Ok(Some(resolved)) => Ok(resolved.value),
            Ok(None) => Err(failed(format!(
                "the photo store's credential {reference} isn't set"
            ))),
            // The provider's own words could quote a secret.
            Err(_) => Err(unavailable(format!(
                "couldn't read the photo store's credential {reference}"
            ))),
        }
    }
}

impl AttachmentBackup for S3Backup {
    fn put<'a>(
        &'a self,
        key: &'a str,
        media_type: ImageMediaType,
        data: &'a [u8],
    ) -> AttachmentFuture<'a, ()> {
        Box::pin(self.put_object(key, media_type, data))
    }

    fn get<'a>(&'a self, key: &'a str, max_bytes: u64) -> AttachmentFuture<'a, Vec<u8>> {
        Box::pin(self.get_object(key, max_bytes))
    }
}

/// The `Host` header the client sends: the port only when it isn't the
/// scheme's own.
fn host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// What an answer other than 200 means.
async fn refusal(method: &Method, response: Response) -> AttachmentError {
    let status = response.status().as_u16();
    let code = error_code(response).await;
    let answer = match &code {
        Some(code) => format!("{status} {code}"),
        None => status.to_string(),
    };
    match (status, code.as_deref()) {
        // Supabase says this of a missing bucket too; only its answer to a
        // `PUT` tells the two apart.
        (404, Some("NoSuchKey")) if *method == Method::GET => AttachmentError::new(
            AttachmentErrorKind::NotFound,
            "the photo store doesn't have the photo",
        ),
        (_, Some("RequestTimeTooSkewed")) => failed(format!(
            "the photo store refused the request's time ({answer}): this machine's clock is wrong"
        )),
        (_, Some("AuthorizationHeaderMalformed")) => failed(format!(
            "the photo store is in another region ({answer}): correct \"region\""
        )),
        (_, Some("NoSuchBucket")) => failed(format!(
            "the photo store has no such bucket ({answer}): create it, or correct \"bucket\""
        )),
        // S3's `RequestTimeout` is a 400, and 423 is Supabase's
        // `ResourceLocked`.
        (408 | 423 | 425 | 429 | 500..=599, _) | (400, Some("RequestTimeout")) => {
            unavailable(format!("the photo store can't answer right now ({answer})"))
        }
        (401 | 403, _) => failed(format!(
            "the photo store refused the access keys ({answer}): check both credentials, their \
             rights to the bucket, and \"region\""
        )),
        (300..=399, _) => failed(format!(
            "the photo store sent a redirect ({answer}), which isn't followed: check \"endpoint\" \
             and \"region\""
        )),
        (404, _) => failed(format!(
            "there is no S3 store at \"endpoint\" ({answer}): check its path"
        )),
        _ => failed(format!("the photo store refused the request ({answer})")),
    }
}

/// S3's code for an error, such as `NoSuchKey`, from its XML body. Only
/// letters, as S3's are: anything else could be a key or a signature.
async fn error_code(mut response: Response) -> Option<String> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_ERROR_BYTES {
            break;
        }
    }
    let body = String::from_utf8_lossy(&body);
    let (code, _) = body.split_once("<Code>")?.1.split_once("</Code>")?;
    let is_code = (1..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphabetic());
    is_code.then(|| code.to_owned())
}

/// A call that got no whole answer. reqwest's own message names the URL.
fn disconnected(error: &reqwest::Error) -> AttachmentError {
    unavailable(if error.is_timeout() {
        "the photo store took too long to answer"
    } else if error.is_connect() {
        "couldn't connect to the photo store"
    } else {
        "the connection to the photo store broke"
    })
}

fn unavailable(message: impl Into<String>) -> AttachmentError {
    AttachmentError::new(AttachmentErrorKind::Unavailable, message)
}

fn failed(message: impl Into<String>) -> AttachmentError {
    AttachmentError::new(AttachmentErrorKind::ReadFailed, message)
}
