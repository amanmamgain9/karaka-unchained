//! Reads request bodies. A prompt's may carry photos, so it may be far
//! larger than any other, and only a few that large are held at once.
//! (Karaka: `readObject`, `transport-http/src/http.ts`, whose one limit is
//! `maxBodyBytes`.)
//!
//! Call it once the request's credential is verified.

use std::fmt::Display;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body::Body;
use http_body_util::BodyExt;
use karaka_attachment::ImageLimits;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout, timeout_at};

use crate::error::{AppError, REQUEST_TOO_LARGE, REQUEST_TOO_SLOW};

/// The size above which a body needs [`Room`].
const LARGE: usize = 1_048_576;
/// How many bodies that large are held at once.
const LARGE_AT_ONCE: usize = 4;
/// The longest a large body may go without sending more.
const IDLE: Duration = Duration::from_secs(15);
/// The longest a large body may take once it has room: 21 MB at 1.4 Mbit/s.
const WHOLE: Duration = Duration::from_secs(2 * 60);
/// How long a refused body is still read, and dropped, so that its sender
/// gets to the answer: one still sending when the connection closes sees
/// only that.
const DISCARD: Duration = Duration::from_secs(10);
/// A string this long counts as a photo until the body is parsed.
const LONG_STRING: usize = 1_024;

/// Room in memory for one large body, given back when dropped. Whoever
/// holds the body's photos keeps it with them.
#[derive(Debug, Default)]
pub struct Room {
    _permit: Option<OwnedSemaphorePermit>,
}

/// A body that was read.
#[derive(Debug)]
pub struct RequestBody {
    pub value: Value,
    pub room: Room,
}

/// Why one wasn't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyError {
    /// The connection failed.
    Broken(String),
    NotJson(String),
    /// Over this many bytes, its photos not counted.
    TooLarge(usize),
    /// Larger than one with all the photos these limits allow.
    TooLargeWithPhotos(ImageLimits),
    /// Large, and too slow to keep its [`Room`].
    TooSlow,
}

impl BodyError {
    /// The message for the sender, when there is more to say than that the
    /// request is invalid.
    pub fn shown(&self) -> Option<String> {
        match self {
            Self::TooLargeWithPhotos(limits) => Some(limits.too_large_message()),
            Self::TooSlow => Some("The upload took too long. Try again.".into()),
            Self::Broken(_) | Self::NotJson(_) | Self::TooLarge(_) => None,
        }
    }
}

impl From<BodyError> for AppError {
    fn from(error: BodyError) -> Self {
        let shown = error.shown().unwrap_or_default();
        match error {
            BodyError::Broken(message) => Self::internal(message),
            BodyError::NotJson(message) => Self::bad_request(message),
            BodyError::TooLarge(most) => {
                Self::bad_request(format!("request body exceeds {most} bytes"))
            }
            BodyError::TooLargeWithPhotos(_) => Self::coded(REQUEST_TOO_LARGE, shown),
            BodyError::TooSlow => Self::coded(REQUEST_TOO_SLOW, shown),
        }
    }
}

/// Reads every route's bodies.
#[derive(Debug)]
pub struct BodyReader {
    large: Arc<Semaphore>,
}

impl Default for BodyReader {
    fn default() -> Self {
        Self {
            large: Arc::new(Semaphore::new(LARGE_AT_ONCE)),
        }
    }
}

impl BodyReader {
    /// The body as JSON, at most `most` bytes, and beside them the photos
    /// `photos` allows, in a top-level `content` list.
    ///
    /// Past 1 MiB it waits for [`Room`] before it reads on, so its sender
    /// waits too. A sender that then stalls, goes, or takes too long loses
    /// the room at once. One that goes while still waiting for room is
    /// noticed when its turn comes.
    ///
    /// # Errors
    ///
    /// See [`BodyError`].
    pub async fn read<B>(
        &self,
        body: B,
        most: usize,
        photos: Option<ImageLimits>,
    ) -> Result<RequestBody, BodyError>
    where
        B: Body<Data = Bytes>,
        B::Error: Display,
    {
        let mut body = pin!(body);
        let (whole, too_large) = match photos {
            None => (most, BodyError::TooLarge(most)),
            Some(limits) => (
                most.saturating_add(usize::try_from(limits.max_message_base64()).unwrap_or(most)),
                BodyError::TooLargeWithPhotos(limits),
            ),
        };
        let declared = body
            .size_hint()
            .exact()
            .map(|length| usize::try_from(length).unwrap_or(usize::MAX));
        let mut fits = declared.is_none_or(|length| length <= whole);
        let mut bytes: Vec<u8> = Vec::new();
        let mut room = Room::default();
        let mut deadline = None;
        while fits {
            let frame = match deadline {
                None => body.frame().await,
                Some(deadline) => timeout_at(deadline, timeout(IDLE, body.frame()))
                    .await
                    .unwrap_or_else(Err)
                    .map_err(|_| BodyError::TooSlow)?,
            };
            let Some(frame) = frame else {
                return parse(bytes, room, most).await;
            };
            let frame = frame.map_err(|error| BodyError::Broken(error.to_string()))?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            let length = bytes.len() + data.len();
            fits = length <= whole;
            if fits && length > LARGE && deadline.is_none() {
                room = Room {
                    _permit: Arc::clone(&self.large).acquire_owned().await.ok(),
                };
                deadline = Some(Instant::now() + WHOLE);
                // Grown once, rather than copied each time it doubles.
                let whole = declared.unwrap_or(length);
                let _ = bytes.try_reserve_exact(whole.saturating_sub(bytes.len()));
            }
            if fits {
                bytes.extend_from_slice(&data);
            }
        }
        drop((bytes, room));
        let rest = async { while let Some(Ok(_)) = body.frame().await {} };
        let _ = timeout(DISCARD, rest).await;
        Err(too_large)
    }
}

/// The JSON of `bytes`, off the async threads when it is large.
async fn parse(bytes: Vec<u8>, room: Room, most: usize) -> Result<RequestBody, BodyError> {
    if bytes.len() <= LARGE {
        return parse_now(&bytes, most).map(|value| RequestBody { value, room });
    }
    tokio::task::spawn_blocking(move || {
        parse_now(&bytes, most).map(|value| RequestBody { value, room })
    })
    .await
    .unwrap_or_else(|error| Err(BodyError::Broken(error.to_string())))
}

/// Everything but the photos must fit in `most`. That is checked twice:
/// before parsing, since a list of 20 million small values would take many
/// times its size in memory, and after, when it is known which strings are
/// photos.
fn parse_now(bytes: &[u8], most: usize) -> Result<Value, BodyError> {
    let too_large = Err(BodyError::TooLarge(most));
    if bytes.len() > most && bytes.len() - long_strings(bytes) > most {
        return too_large;
    }
    let text = String::from_utf8_lossy(bytes);
    let value: Value =
        serde_json::from_str(&text).map_err(|error| BodyError::NotJson(error.to_string()))?;
    if bytes.len() > most && bytes.len().saturating_sub(photo_data(&value)) > most {
        return too_large;
    }
    Ok(value)
}

/// How many bytes of JSON text are in long strings.
fn long_strings(json: &[u8]) -> usize {
    let mut total = 0;
    let mut rest = json;
    while let Some(open) = rest.iter().position(|byte| *byte == b'"') {
        rest = &rest[open + 1..];
        let mut end = 0;
        while end < rest.len() && rest[end] != b'"' {
            end += if rest[end] == b'\\' { 2 } else { 1 };
        }
        let end = end.min(rest.len());
        if end >= LONG_STRING {
            total += end;
        }
        rest = rest.get(end + 1..).unwrap_or_default();
    }
    total
}

/// How many bytes the photos in a prompt's `content` take.
fn photo_data(body: &Value) -> usize {
    let parts = body.get("content").and_then(Value::as_array);
    parts
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "image")
        .filter_map(|part| part["data"].as_str())
        .map(str::len)
        .sum()
}

#[cfg(test)]
mod tests {
    use karaka_webserver::body::{BodySender, channel, full};
    use serde_json::json;

    use super::*;

    const ORDINARY: usize = 1_000;

    fn limits() -> Option<ImageLimits> {
        Some(ImageLimits::default())
    }

    /// A body whose first 1.5 MB are sent.
    async fn large() -> (BodySender, karaka_webserver::Body) {
        let (sender, body) = channel(16);
        sender.send(vec![b' '; 1_500_000]).await.unwrap();
        (sender, body)
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_body_that_stalls_or_trickles_loses_its_room() {
        let reader = BodyReader::default();
        let started = Instant::now();
        let (_sender, body) = large().await;
        let read = reader.read(body, ORDINARY, limits()).await;
        assert_eq!(read.unwrap_err(), BodyError::TooSlow);
        assert_eq!(started.elapsed().as_secs(), 15);
        assert_eq!(reader.large.available_permits(), 4);

        let started = Instant::now();
        let (sender, body) = large().await;
        let trickle = async {
            while sender.send(" ").await.is_ok() {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        };
        let (read, ()) = tokio::join!(reader.read(body, ORDINARY, limits()), trickle);
        assert_eq!(read.unwrap_err(), BodyError::TooSlow);
        assert!((120..=130).contains(&started.elapsed().as_secs()));
        assert_eq!(reader.large.available_permits(), 4);
    }

    #[tokio::test]
    async fn room_is_held_as_long_as_the_body_and_given_back_when_its_sender_goes() {
        let reader = BodyReader::default();
        let (sender, body) = large().await;
        sender.abort("gone".into()).await;
        let read = reader.read(body, ORDINARY, limits()).await;
        assert_eq!(read.unwrap_err(), BodyError::Broken("gone".into()));
        assert_eq!(reader.large.available_permits(), 4);

        let photo = json!({ "type": "image", "data": "x".repeat(1_500_000) });
        let body = json!({ "content": [photo] }).to_string();
        let read = reader.read(full(body), ORDINARY, limits()).await.unwrap();
        assert_eq!(reader.large.available_permits(), 3);
        drop(read);
        assert_eq!(reader.large.available_permits(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_too_large_is_read_to_its_end_and_dropped() {
        let reader = BodyReader::default();
        // Its length unsaid.
        let (sender, body) = channel(1);
        let send = async move {
            for _ in 0..30 {
                sender.send(vec![b' '; 1_000_000]).await.unwrap();
            }
        };
        let (read, ()) = tokio::join!(reader.read(body, ORDINARY, limits()), send);
        assert_eq!(
            read.unwrap_err(),
            BodyError::TooLargeWithPhotos(ImageLimits::default())
        );
        assert_eq!(reader.large.available_permits(), 4);
        // One that never ends is answered all the same.
        let (_sender, body) = large().await;
        let read = reader.read(body, ORDINARY, None).await;
        assert_eq!(read.unwrap_err(), BodyError::TooLarge(ORDINARY));
    }

    /// Small values would take many times their text in memory.
    #[test]
    fn only_long_strings_are_parsed_past_the_ordinary_limit() {
        let zeros = format!("[{}0]", "0,".repeat(2_000));
        assert_eq!(
            parse_now(zeros.as_bytes(), ORDINARY),
            Err(BodyError::TooLarge(ORDINARY))
        );
        // Not even when it isn't JSON.
        let open = format!("[\"{}\",{}", "x".repeat(5_000), "[".repeat(2_000));
        assert_eq!(
            parse_now(open.as_bytes(), ORDINARY),
            Err(BodyError::TooLarge(ORDINARY))
        );
        let escaped = format!(
            r#"["{}", "\"", "{}"#,
            r#"\""#.repeat(600),
            "x".repeat(1_024)
        );
        assert_eq!(long_strings(escaped.as_bytes()), 2_224);
        assert_eq!(long_strings(br#"["short", "\"#), 0);
    }
}
