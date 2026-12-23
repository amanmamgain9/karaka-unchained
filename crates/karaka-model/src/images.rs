//! Reads a request's photos before its provider formats it.
//!
//! Every model a [`ModelRegistry`](crate::ModelRegistry) hands out is
//! wrapped in [`WithImages`], so the agent loop and compaction send a
//! history with references in it and never handle bytes. A request with no
//! image goes to the provider as it came. In one with images, each becomes:
//!
//! - text saying it was left out, for a model that reads only text. (dsh:
//!   `projectImagesForTextModel`, `llm/src/content.ts:334-365`, applied in
//!   `llm/src/index.ts:1101-1105`.) dsh's text ends with the attachment's
//!   hash; an application's id would tell the model nothing;
//! - its bytes, read from the application;
//! - [`IMAGE_UNAVAILABLE`], when the photo is gone or nothing is set to
//!   read it from. Karaka's own: dsh fails the request
//!   (`llm-pi-ai/src/adapter.ts:394-403`), but there the photos are dsh's
//!   own files. Here a user can delete one in the application, and the chat
//!   has to keep working.
//!
//! - [`IMAGE_UNREADABLE`], when it can't be read and trying again won't help,
//!   such as when the application refuses it. Every request repeats the whole
//!   chat, so failing on it would end every later turn too.
//!
//! A temporary failure ends the call with a retryable kind, so the retry
//! plugin tries the step again, photos and all.
//!
//! The bytes live as long as the request. The next step of the same turn
//! reads them again (open ends).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use futures_util::stream::{self, StreamExt, TryStreamExt};
use karaka_attachment::{Attachments, ImageBytes, ImageRef};

use crate::{
    Block, ErrorKind, EventStream, Model, ModelError, ModelInfo, ModelInfoError, Request,
    RetryPolicy,
};

/// What a model reads in place of a photo that is gone.
pub const IMAGE_UNAVAILABLE: &str =
    "[image no longer available; earlier replies in this chat may have seen it]";

/// What a model reads in place of a photo that can't be read, now or later.
pub const IMAGE_UNREADABLE: &str =
    "[image could not be loaded this time; earlier replies in this chat may have seen it]";

/// What a model that reads only text is told in place of a photo.
const TEXT_ONLY: &str = "[image omitted because this model accepts text only]";

/// How many photos of one request are read at once: enough that a chat of 20
/// doesn't wait for them one by one, without flooding the application.
const CONCURRENT_READS: usize = 4;

/// Where photos are read from. Shared by a registry and its models, so it
/// can be set after they are registered.
pub(crate) type AttachmentsCell = Arc<OnceLock<Arc<dyn Attachments>>>;

/// `inner`, with each request's photos read first.
pub(crate) struct WithImages {
    inner: Arc<dyn Model>,
    attachments: AttachmentsCell,
}

impl WithImages {
    pub(crate) fn new(inner: Arc<dyn Model>, attachments: AttachmentsCell) -> Self {
        Self { inner, attachments }
    }
}

impl Model for WithImages {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn stream(&self, request: Request) -> EventStream {
        if images(&request).next().is_none() {
            return self.inner.stream(request);
        }
        let inner = Arc::clone(&self.inner);
        let attachments = self.attachments.get().cloned();
        // One future that ends in the provider's stream, then that stream.
        // It runs only when polled, and dropping it drops the reads.
        Box::pin(
            stream::once(async move {
                let request = prepare(inner.as_ref(), attachments.as_deref(), request).await?;
                Ok(inner.stream(request))
            })
            .try_flatten(),
        )
    }

    fn retry_policy(&self) -> RetryPolicy {
        self.inner.retry_policy()
    }

    fn model_info(&self, model: &str) -> Result<ModelInfo, ModelInfoError> {
        self.inner.model_info(model)
    }
}

/// The photos in `request`, one per block.
fn images(request: &Request) -> impl Iterator<Item = &ImageRef> {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            Block::Image(image) => Some(&image.reference),
            _ => None,
        })
}

/// How reading a photo that isn't gone ended.
enum Photo {
    Read(Arc<ImageBytes>),
    Unreadable,
}

/// `request` with every image's bytes read, or text in its place.
async fn prepare(
    model: &dyn Model,
    attachments: Option<&dyn Attachments>,
    mut request: Request,
) -> Result<Request, ModelError> {
    let reads_images = model
        .model_info(&request.model)
        .is_ok_and(|info| info.reads_images);
    let photos = match attachments {
        Some(attachments) if reads_images => read_all(attachments, &request).await?,
        _ => HashMap::new(),
    };
    let missing = if reads_images {
        IMAGE_UNAVAILABLE
    } else {
        TEXT_ONLY
    };
    for block in request.messages.iter_mut().flat_map(|m| &mut m.content) {
        let Block::Image(image) = block else {
            continue;
        };
        match photos.get(&image.reference.attachment_id) {
            Some(Photo::Read(bytes)) => image.bytes = Some(Arc::clone(bytes)),
            Some(Photo::Unreadable) => *block = Block::Text(IMAGE_UNREADABLE.into()),
            None => *block = Block::Text(missing.into()),
        }
    }
    Ok(request)
}

/// Each photo in `request`, by id, each read once. One that is gone isn't in
/// the map.
async fn read_all(
    attachments: &dyn Attachments,
    request: &Request,
) -> Result<HashMap<String, Photo>, ModelError> {
    // Whose photos these are is the application's to check, by the chat.
    let session_id = request.session_id.as_deref().ok_or_else(|| {
        ModelError::new(
            ErrorKind::InvalidRequest,
            "the request has images but names no session to read them for",
        )
    })?;
    let mut seen = HashSet::new();
    // A list of futures, none of them started, rather than a lazy `map`: the
    // compiler can't show that a stream holding its closure is `Send`.
    let reads: Vec<_> = images(request)
        .filter(|image| seen.insert(&image.attachment_id))
        .map(|image| read(attachments, session_id, image))
        .collect();
    stream::iter(reads)
        .buffered(CONCURRENT_READS)
        .try_filter_map(|photo| async move { Ok(photo) })
        .try_collect()
        .await
}

/// One photo with its id, or `None` when it is gone.
async fn read(
    attachments: &dyn Attachments,
    session_id: &str,
    image: &ImageRef,
) -> Result<Option<(String, Photo)>, ModelError> {
    let id = &image.attachment_id;
    match attachments.read(session_id, image).await {
        Ok(bytes) => Ok(Some((id.clone(), Photo::Read(Arc::new(bytes))))),
        Err(error) if error.is_gone() => Ok(None),
        Err(error) if error.is_temporary() => Err(ModelError::new(
            ErrorKind::Network,
            format!("couldn't read image \"{id}\": {error}"),
        )),
        Err(_) => Ok(Some((id.clone(), Photo::Unreadable))),
    }
}
