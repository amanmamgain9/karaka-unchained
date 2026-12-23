//! The attachment seam: photos an application stores, which a chat's
//! messages refer to by [`ImageRef`], and the [`Attachments`] port that
//! finds and reads them. (dsh: `packages/attachment/attachment`.)
//!
//! A session log stores only the reference. The bytes are read right before
//! a model call and dropped after it.
//!
//! # Where this differs from dsh
//!
//! dsh's `AttachmentStore` is its own: it validates, resizes and saves the
//! images it is given. In Karaka the application stores each photo, and a
//! prompt names it by the application's id. So this port has:
//!
//! - no saving. The photo exists before the prompt does;
//! - no resizing. dsh's `readImageRequest` makes a smaller copy for each
//!   request; Karaka sends the photo as it is, so [`ImageLimits`] stays
//!   within what the providers accept;
//! - a session id on every call, since the application checks that the photo
//!   belongs to that chat's user. A dsh id is the hash of the bytes and
//!   checks nobody;
//! - [`lookup`](Attachments::lookup), from the ids in a prompt to the
//!   references a log stores. In dsh saving an image gives its reference.
//!
//! dsh's files, which a model reads by path, aren't here.

mod error;
mod image;
mod limits;
mod memory;

use std::future::Future;
use std::pin::Pin;

pub use error::{AttachmentError, AttachmentErrorKind};
pub use image::{ImageBytes, ImageDimensions, ImageMediaType, ImageRef};
pub use limits::ImageLimits;
pub use memory::InMemoryAttachments;

/// What [`Attachments`]' methods return. Dropping it cancels the work, where
/// dsh passes an `AbortSignal`.
pub type AttachmentFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, AttachmentError>> + Send + 'a>>;

/// Finds and reads the photos an application stores. (dsh:
/// `AttachmentStore`, `attachment/src/index.ts:53-265`; the crate docs say
/// how this differs.)
pub trait Attachments: Send + Sync {
    /// What a prompt's images must stay within. (dsh: `imageLimits`.)
    fn limits(&self) -> ImageLimits;

    /// The references for `ids`, in the same order, for a prompt to
    /// `session_id`.
    ///
    /// # Errors
    ///
    /// Fails as a whole when any of them is missing or isn't this chat's to
    /// use, as [`AttachmentErrorKind::NotFound`] either way: whether someone
    /// else's photo exists is not for the caller to learn.
    fn lookup<'a>(
        &'a self,
        session_id: &'a str,
        ids: &'a [String],
    ) -> AttachmentFuture<'a, Vec<ImageRef>>;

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
