//! [`LocalAttachments`]: checks, saves and reads photos.

use std::sync::Arc;
use std::time::Duration;

use karaka_attachment::{
    AttachmentBackup, AttachmentError, AttachmentErrorKind, AttachmentFuture, Attachments,
    ImageBytes, ImageLimits, ImageMediaType, ImageRef, SaveImage, attachment_key,
};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::config::AttachmentLocalConfig;
use crate::folder::{Folder, Found, hash};
use crate::image::detect;
use crate::worker::Worker;
use crate::{Log, Quiet};

/// How long the lasting store may take to send one photo back.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// The photos in a folder. (dsh: `LocalAttachmentStore`,
/// `attachment-local/src/index.ts`.)
pub struct LocalAttachments {
    folder: Arc<Folder>,
    limits: ImageLimits,
    backup: Option<Arc<dyn AttachmentBackup>>,
    /// Tells the worker of each photo saved. Dropping it stops the worker.
    saved: mpsc::UnboundedSender<String>,
    log: Log,
    unreadable: Quiet,
}

impl LocalAttachments {
    /// The photos in `folder`, copied to `backup` when there is one, and
    /// the task that copies and clears. Call it in a Tokio runtime.
    ///
    /// Nothing is created until a photo is saved, so a folder that can't be
    /// used fails then.
    pub fn open(
        folder: impl Into<std::path::PathBuf>,
        config: &AttachmentLocalConfig,
        backup: Option<Arc<dyn AttachmentBackup>>,
        log: Log,
    ) -> Self {
        let folder = Arc::new(Folder::new(folder.into()));
        let (saved, received) = mpsc::unbounded_channel();
        let worker = Worker {
            folder: Arc::clone(&folder),
            backup: backup.clone(),
            max_age: config.max_age,
            max_bytes: config.max_bytes,
            log: Arc::new(Quiet::new(Arc::clone(&log))),
        };
        tokio::spawn(worker.run(received));
        Self {
            folder,
            limits: config.limits,
            backup,
            saved,
            unreadable: Quiet::new(Arc::clone(&log)),
            log,
        }
    }

    /// The photo on disk under `key`.
    async fn on_disk(&self, key: &str, image: &ImageRef) -> Result<ImageBytes, AttachmentError> {
        let (folder, name) = (Arc::clone(&self.folder), key.to_owned());
        let (bytes, media_type) = (image.bytes, image.media_type);
        blocking(move || match folder.read(&name, Some(bytes)) {
            Ok(Found::Photo(data)) => checked(data, media_type),
            Ok(Found::Missing) => Err(AttachmentError::new(
                AttachmentErrorKind::NotFound,
                "The image is missing.",
            )),
            Ok(Found::Corrupt) => Err(corrupt()),
            Err(error) => Err(AttachmentError::new(
                AttachmentErrorKind::ReadFailed,
                format!("The image couldn't be read: {error}"),
            )),
        })
        .await
    }

    /// The photo from the lasting store, kept on disk again.
    async fn fetch(
        &self,
        backup: &dyn AttachmentBackup,
        key: String,
        image: &ImageRef,
    ) -> Result<ImageBytes, AttachmentError> {
        let data = timeout(FETCH_TIMEOUT, backup.get(&key, image.bytes))
            .await
            .unwrap_or_else(|_| {
                Err(AttachmentError::new(
                    AttachmentErrorKind::Unavailable,
                    "The image store took too long to answer.",
                ))
            })?;
        let (folder, media_type) = (Arc::clone(&self.folder), image.media_type);
        let bytes = image.bytes;
        blocking(move || {
            if data.len() as u64 != bytes || !key.ends_with(&hash(&data)) {
                return Err(corrupt());
            }
            // Without room for it here, the next read fetches it again.
            let _ = folder.write(&key, &data).and_then(|()| folder.mark(&key));
            checked(data, media_type)
        })
        .await
    }
}

impl Attachments for LocalAttachments {
    fn limits(&self) -> ImageLimits {
        self.limits
    }

    fn check<'a>(&'a self, image: &'a SaveImage) -> AttachmentFuture<'a, ImageRef> {
        let (image, limits) = (image.clone(), self.limits);
        Box::pin(blocking(move || examine(&image, &limits)))
    }

    fn save<'a>(&'a self, session_id: &'a str, image: SaveImage) -> AttachmentFuture<'a, ImageRef> {
        let (limits, session_id) = (self.limits, session_id.to_owned());
        let (folder, log) = (Arc::clone(&self.folder), Arc::clone(&self.log));
        Box::pin(async move {
            let (key, reference) = blocking(move || {
                let reference = examine(&image, &limits)?;
                let key = attachment_key(&session_id, &reference.attachment_id)?;
                folder.write(&key, &image.data).map_err(|error| {
                    let folder = folder.root().display();
                    log(&format!(
                        "attachment-local: couldn't save an image in {folder}: {error}"
                    ));
                    AttachmentError::new(
                        AttachmentErrorKind::WriteFailed,
                        "The image couldn't be saved.",
                    )
                })?;
                Ok((key, reference))
            })
            .await?;
            let _ = self.saved.send(key);
            Ok(reference)
        })
    }

    /// From disk, else from the lasting store.
    fn read<'a>(
        &'a self,
        session_id: &'a str,
        image: &'a ImageRef,
    ) -> AttachmentFuture<'a, ImageBytes> {
        Box::pin(async move {
            let key = attachment_key(session_id, &image.attachment_id)?;
            let missing = match self.on_disk(&key, image).await {
                Ok(photo) => return Ok(photo),
                Err(error) => error,
            };
            let failure = match &self.backup {
                None => missing,
                Some(backup) => match self.fetch(backup.as_ref(), key, image).await {
                    Ok(photo) => return Ok(photo),
                    // Neither has it. What the disk said may say more.
                    Err(error) if error.is_gone() => missing,
                    Err(error) => error,
                },
            };
            if !failure.is_gone() {
                self.unreadable.say(&format!(
                    "attachment-local: couldn't read an image ({}): {failure}",
                    failure.code()
                ));
            }
            Err(failure)
        })
    }
}

/// Everything `image` is checked for, and the reference it gets. (dsh:
/// `prepareImageFile`, `store.ts:99`, less the resizing.)
fn examine(image: &SaveImage, limits: &ImageLimits) -> Result<ImageRef, AttachmentError> {
    let bytes = image.data.len() as u64;
    limits.check_bytes(bytes)?;
    let detected = detect(&image.data).ok_or_else(|| {
        AttachmentError::new(
            AttachmentErrorKind::InvalidImage,
            "This isn't a whole PNG, JPEG, WebP or GIF image.",
        )
    })?;
    if detected.media_type != image.media_type {
        return Err(AttachmentError::new(
            AttachmentErrorKind::TypeMismatch,
            format!(
                "The image was sent as {}, but it is {}.",
                image.media_type.as_str(),
                detected.media_type.as_str()
            ),
        ));
    }
    limits.check_dimensions(detected.width, detected.height)?;
    Ok(ImageRef {
        name: image.name.as_deref().and_then(display_name),
        ..ImageRef::new(
            format!("sha256:{}", hash(&image.data)),
            detected.media_type,
            bytes,
            detected.width,
            detected.height,
        )
    })
}

/// The file's own name, without the folders it was in on the sender's
/// machine, control characters, or more than 255 characters. (dsh:
/// `displayName`, `store.ts:29-37`.)
fn display_name(name: &str) -> Option<String> {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = leaf.chars().filter(|c| !c.is_ascii_control()).collect();
    let mut left = 255;
    let short: String = clean
        .trim()
        .chars()
        .take_while(|c| {
            // As JavaScript counts them.
            let fits = c.len_utf16() <= left;
            left -= if fits { c.len_utf16() } else { left };
            fits
        })
        .collect();
    (!short.is_empty()).then_some(short)
}

/// `data`, whose digest is right, once it is what the reference says. A
/// provider refuses an image that isn't what it is told.
fn checked(data: Vec<u8>, media_type: ImageMediaType) -> Result<ImageBytes, AttachmentError> {
    if ImageMediaType::detect(&data) != Some(media_type) {
        return Err(corrupt());
    }
    Ok(ImageBytes { media_type, data })
}

fn corrupt() -> AttachmentError {
    AttachmentError::new(
        AttachmentErrorKind::Corrupt,
        "The stored image isn't the one that was sent.",
    )
}

/// Runs `work` on Tokio's blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AttachmentError> + Send + 'static,
) -> Result<T, AttachmentError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| {
            Err(AttachmentError::new(
                AttachmentErrorKind::ReadFailed,
                format!("The image couldn't be read: {error}"),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::display_name;

    #[test]
    fn a_name_is_cleaned_as_dsh_cleans_it() {
        let long = "é".repeat(300);
        for (name, clean) in [
            ("wall.png", Some("wall.png")),
            ("/home/ann/wall.png", Some("wall.png")),
            ("C:\\Users\\ann\\wall.png", Some("wall.png")),
            (" a\u{0}b\n.png\u{7f} ", Some("ab.png")),
            ("photos/", None),
            ("  ", None),
            (long.as_str(), Some(&long[..255 * 2])),
        ] {
            assert_eq!(display_name(name).as_deref(), clean, "{name:?}");
        }
    }
}
