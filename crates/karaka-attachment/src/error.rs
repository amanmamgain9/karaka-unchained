use std::error::Error;
use std::fmt;

/// Why a photo couldn't be saved or read. (dsh: `AttachmentError`,
/// `attachment/src/error.ts:46-60`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentError {
    pub kind: AttachmentErrorKind,
    /// What went wrong, for a person. No bytes, paths or addresses.
    pub message: String,
}

/// The kind of failure, which decides what a chat does about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentErrorKind {
    /// Too many images in a message or a chat.
    TooMany,
    /// Too many image bytes in a message or a chat.
    TotalTooLarge,
    /// Not a whole image of a kind Karaka takes.
    InvalidImage,
    /// The bytes are another type than the one declared.
    TypeMismatch,
    /// Too many bytes in one image.
    TooLarge,
    /// Too many pixels on a side.
    DimensionTooLarge,
    /// The reference, or the chat's id, can't name a photo. See
    /// [`attachment_key`](crate::attachment_key).
    InvalidRef,
    /// It couldn't be saved.
    WriteFailed,
    /// The photo is gone, or isn't this chat's.
    NotFound,
    /// It couldn't be read this time, and trying again may work: the
    /// lasting store was down, say. Karaka's own: dsh reads its own disk and
    /// has no such failure.
    Unavailable,
    /// It couldn't be read, and trying again won't help.
    ReadFailed,
    /// The bytes aren't the ones the reference names.
    Corrupt,
}

impl AttachmentError {
    pub fn new(kind: AttachmentErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// dsh's code for it, such as `ATTACHMENT_NOT_FOUND`
    /// (`attachment/src/error.ts:3-28`). [`Unavailable`] has none of its
    /// own, and takes the code for a failed read.
    ///
    /// [`Unavailable`]: AttachmentErrorKind::Unavailable
    pub fn code(&self) -> &'static str {
        match self.kind {
            AttachmentErrorKind::TooMany => "TOO_MANY_IMAGES",
            AttachmentErrorKind::TotalTooLarge => "IMAGES_TOO_LARGE",
            AttachmentErrorKind::InvalidImage => "INVALID_IMAGE",
            AttachmentErrorKind::TypeMismatch => "IMAGE_TYPE_MISMATCH",
            AttachmentErrorKind::TooLarge => "IMAGE_TOO_LARGE",
            AttachmentErrorKind::DimensionTooLarge => "IMAGE_DIMENSION_TOO_LARGE",
            AttachmentErrorKind::InvalidRef => "INVALID_ATTACHMENT_REF",
            AttachmentErrorKind::WriteFailed => "ATTACHMENT_WRITE_FAILED",
            AttachmentErrorKind::NotFound => "ATTACHMENT_NOT_FOUND",
            AttachmentErrorKind::Unavailable | AttachmentErrorKind::ReadFailed => {
                "ATTACHMENT_READ_FAILED"
            }
            AttachmentErrorKind::Corrupt => "ATTACHMENT_CORRUPT",
        }
    }

    /// Whether the image itself is refused, so its sender is told why.
    /// (dsh: `isImageAdmissionError`.)
    pub fn is_refusal(&self) -> bool {
        matches!(
            self.kind,
            AttachmentErrorKind::TooMany
                | AttachmentErrorKind::TotalTooLarge
                | AttachmentErrorKind::InvalidImage
                | AttachmentErrorKind::TypeMismatch
                | AttachmentErrorKind::TooLarge
                | AttachmentErrorKind::DimensionTooLarge
                | AttachmentErrorKind::InvalidRef
        )
    }

    /// Whether the photo is gone for good.
    pub fn is_gone(&self) -> bool {
        self.kind == AttachmentErrorKind::NotFound
    }

    /// Whether the same call may work later.
    pub fn is_temporary(&self) -> bool {
        self.kind == AttachmentErrorKind::Unavailable
    }
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for AttachmentError {}
