use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use crate::{
    AttachmentError, AttachmentErrorKind, AttachmentFuture, Attachments, ImageBytes, ImageLimits,
    ImageRef, SaveImage,
};

/// Photos a host sets, held in memory: for tests.
#[derive(Debug, Default)]
pub struct InMemoryAttachments {
    limits: ImageLimits,
    /// By chat and photo id.
    photos: RwLock<HashMap<(String, String), (ImageRef, ImageBytes)>>,
}

impl InMemoryAttachments {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limits(mut self, limits: ImageLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Lets the chat `session_id` use a photo.
    pub fn insert(&self, session_id: impl Into<String>, image: ImageRef, data: Vec<u8>) {
        let bytes = ImageBytes {
            media_type: image.media_type,
            data,
        };
        self.photos
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                (session_id.into(), image.attachment_id.clone()),
                (image, bytes),
            );
    }

    /// Deletes the chat's photo, and says whether it had it.
    pub fn remove(&self, session_id: &str, attachment_id: &str) -> bool {
        self.photos
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(session_id.to_owned(), attachment_id.to_owned()))
            .is_some()
    }

    fn find(
        &self,
        session_id: &str,
        attachment_id: &str,
    ) -> Result<(ImageRef, ImageBytes), AttachmentError> {
        self.photos
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(session_id.to_owned(), attachment_id.to_owned()))
            .cloned()
            .ok_or_else(|| {
                AttachmentError::new(
                    AttachmentErrorKind::NotFound,
                    format!("image \"{attachment_id}\" isn't in this chat"),
                )
            })
    }
}

impl Attachments for InMemoryAttachments {
    fn limits(&self) -> ImageLimits {
        self.limits
    }

    /// Fails: a host sets these photos with [`insert`](Self::insert).
    fn check<'a>(&'a self, _: &'a SaveImage) -> AttachmentFuture<'a, ImageRef> {
        Box::pin(async { Err(read_only()) })
    }

    /// Fails, as [`check`](Attachments::check) does.
    fn save<'a>(&'a self, _: &'a str, _: SaveImage) -> AttachmentFuture<'a, ImageRef> {
        Box::pin(async { Err(read_only()) })
    }

    fn read<'a>(
        &'a self,
        session_id: &'a str,
        image: &'a ImageRef,
    ) -> AttachmentFuture<'a, ImageBytes> {
        Box::pin(async move { Ok(self.find(session_id, &image.attachment_id)?.1) })
    }
}

fn read_only() -> AttachmentError {
    AttachmentError::new(
        AttachmentErrorKind::WriteFailed,
        "photos held in memory are set by their host",
    )
}
