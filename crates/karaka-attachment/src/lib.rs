//! The attachment seam: the photos in a chat's messages. A message refers to
//! one by [`ImageRef`], and the [`Attachments`] port saves and reads them.
//! (dsh: `packages/attachment/attachment`.)
//!
//! A session log stores only the reference. The bytes are read right before
//! a model call and dropped after it.
//!
//! As in dsh, a photo arrives inside the message, is checked, saved, and
//! named by the hash of its bytes. Karaka's own are:
//!
//! - photos are kept per chat, under [`attachment_key`], so every call names
//!   the chat. dsh keeps one pool for a whole installation;
//! - [`AttachmentBackup`], a lasting copy away from the machine;
//! - no resizing. dsh stores a smaller copy and makes one for each request.
//!   Karaka sends the photo as it is, so [`ImageLimits`] stays within what
//!   the providers accept.
//!
//! dsh's files, which a model reads by path, aren't here.

mod backup;
mod error;
mod image;
mod key;
mod limits;
mod memory;

use std::future::Future;
use std::pin::Pin;

pub use backup::AttachmentBackup;
pub use error::{AttachmentError, AttachmentErrorKind};
pub use image::{ImageBytes, ImageDimensions, ImageMediaType, ImageRef, SaveImage};
pub use key::attachment_key;
pub use limits::ImageLimits;
pub use memory::InMemoryAttachments;

/// What the ports' methods return. Dropping it cancels the work, where dsh
/// passes an `AbortSignal`.
pub type AttachmentFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, AttachmentError>> + Send + 'a>>;

/// Saves and reads the photos in chats. (dsh: `AttachmentStore`,
/// `attachment/src/index.ts:53-265`.)
pub trait Attachments: Send + Sync {
    /// What a prompt's images must stay within. (dsh: `imageLimits`.)
    fn limits(&self) -> ImageLimits;

    /// Checks a photo as [`save`](Self::save) does, without saving it: the
    /// reference it would get. (dsh: `validateImage`.)
    ///
    /// # Errors
    ///
    /// Why it can't be used, as one of the kinds
    /// [`is_refusal`](AttachmentError::is_refusal) names.
    fn check<'a>(&'a self, image: &'a SaveImage) -> AttachmentFuture<'a, ImageRef>;

    /// Checks a photo and saves it for the chat `session_id`. Saving the
    /// same photo again is harmless. (dsh: `saveImage`.)
    ///
    /// # Errors
    ///
    /// Those of [`check`](Self::check), and
    /// [`AttachmentErrorKind::WriteFailed`].
    fn save<'a>(&'a self, session_id: &'a str, image: SaveImage) -> AttachmentFuture<'a, ImageRef>;

    /// The bytes of `image`, for a model call in `session_id`. (dsh:
    /// `readImage`.)
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::NotFound`] when the photo is gone, and
    /// [`AttachmentErrorKind::Unavailable`] when trying again may work.
    fn read<'a>(
        &'a self,
        session_id: &'a str,
        image: &'a ImageRef,
    ) -> AttachmentFuture<'a, ImageBytes>;
}
