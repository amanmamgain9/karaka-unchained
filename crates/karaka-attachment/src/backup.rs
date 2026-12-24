use crate::{AttachmentFuture, ImageMediaType};

/// A second, lasting copy of each photo, away from the machine: an object
/// store the application reads too. (Karaka's own: dsh keeps photos on local
/// disk alone.)
///
/// A photo's key never changes and always names the same bytes, so putting
/// one twice is harmless.
pub trait AttachmentBackup: Send + Sync {
    /// Stores `data` under `key`. When it returns, the store has it.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::Unavailable`](crate::AttachmentErrorKind::Unavailable)
    /// when trying again may work.
    fn put<'a>(
        &'a self,
        key: &'a str,
        media_type: ImageMediaType,
        data: &'a [u8],
    ) -> AttachmentFuture<'a, ()>;

    /// The bytes under `key`, at most `max_bytes` of them.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::NotFound`](crate::AttachmentErrorKind::NotFound)
    /// when there is nothing under `key`, and
    /// [`AttachmentErrorKind::Unavailable`](crate::AttachmentErrorKind::Unavailable)
    /// when trying again may work.
    fn get<'a>(&'a self, key: &'a str, max_bytes: u64) -> AttachmentFuture<'a, Vec<u8>>;
}
