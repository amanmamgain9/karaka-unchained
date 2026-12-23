use std::error::Error;
use std::fmt;

/// Why a photo couldn't be found or read. (dsh: `AttachmentError`,
/// `attachment/src/error.ts:46-60`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentError {
    pub kind: AttachmentErrorKind,
    /// What went wrong, for a person. No bytes and no addresses.
    pub message: String,
}

/// The kind of failure, which decides what a chat does about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentErrorKind {
    /// The photo is gone, or isn't this chat's.
    NotFound,
    /// It couldn't be read this time, and trying again may work: the
    /// application was down, say. Karaka's own: dsh reads its own disk and
    /// has no such failure.
    Unavailable,
    /// It couldn't be read, and trying again won't help.
    ReadFailed,
    /// The bytes aren't the ones the reference names.
    Corrupt,
    /// The reference can't name a photo. See
    /// [`ImageRef::check`](crate::ImageRef::check).
    InvalidRef,
}

impl AttachmentError {
    pub fn new(kind: AttachmentErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// dsh's code for it, such as `ATTACHMENT_NOT_FOUND`
    /// (`attachment/src/error.ts:18-28`). [`Unavailable`] has none of its
    /// own, and takes the code for a failed read.
    ///
    /// [`Unavailable`]: AttachmentErrorKind::Unavailable
    pub fn code(&self) -> &'static str {
        match self.kind {
            AttachmentErrorKind::NotFound => "ATTACHMENT_NOT_FOUND",
            AttachmentErrorKind::Unavailable | AttachmentErrorKind::ReadFailed => {
                "ATTACHMENT_READ_FAILED"
            }
            AttachmentErrorKind::Corrupt => "ATTACHMENT_CORRUPT",
            AttachmentErrorKind::InvalidRef => "INVALID_ATTACHMENT_REF",
        }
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
