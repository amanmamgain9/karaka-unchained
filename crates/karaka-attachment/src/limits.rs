use crate::{AttachmentError, AttachmentErrorKind, ImageRef};

/// What images must stay within. (dsh: `ImageAttachmentLimits`,
/// `attachment/src/types.ts:74-82`, with the defaults in
/// `attachment-local/src/index.ts:33-42`.)
///
/// dsh shrinks an image to suit each model, so its limits say what it can
/// shrink. Karaka sends a photo as it is, so these say what a provider
/// accepts. dsh's pixel count and its per-message byte total aren't here:
/// the limits on a side and on a chat's bytes are stricter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimits {
    /// The largest file. 7,500,000 bytes: 10 MB once written as base64,
    /// which is Claude's limit for one image. (dsh: 20 MiB.)
    pub max_image_bytes: u64,
    /// The longest side, in pixels. 8000: Claude refuses more. (dsh: 8192,
    /// which it can take because it resizes.)
    pub max_image_dimension: u32,
    /// The most images in one message. 20, as in dsh.
    pub max_images_per_message: usize,
    /// The most images in one chat. 20. Karaka's own: every image goes out
    /// again with each request, and providers get stricter above 20 in one.
    pub max_images_per_chat: usize,
    /// The most image bytes in one chat. 15,728,640, which is 20 MiB once
    /// written as base64: dsh's bound on a request's images
    /// (`DEFAULT_MAX_REQUEST_IMAGE_BYTES`, `llm-pi-ai/src/config.ts:58`).
    pub max_chat_image_bytes: u64,
}

impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: 7_500_000,
            max_image_dimension: 8000,
            max_images_per_message: 20,
            max_images_per_chat: 20,
            max_chat_image_bytes: 15_728_640,
        }
    }
}

/// The checks, each failure's message written for the image's sender.
impl ImageLimits {
    /// One image of `bytes` bytes.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::TooLarge`].
    pub fn check_bytes(&self, bytes: u64) -> Result<(), AttachmentError> {
        if bytes > self.max_image_bytes {
            let most = size(self.max_image_bytes);
            return refuse(
                AttachmentErrorKind::TooLarge,
                format!("An image can be at most {most}."),
            );
        }
        Ok(())
    }

    /// One image of `width` by `height` pixels.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::DimensionTooLarge`].
    pub fn check_dimensions(&self, width: u32, height: u32) -> Result<(), AttachmentError> {
        if width.max(height) > self.max_image_dimension {
            let most = self.max_image_dimension;
            return refuse(
                AttachmentErrorKind::DimensionTooLarge,
                format!("An image can be at most {most} pixels on each side."),
            );
        }
        Ok(())
    }

    /// A message with `images` images.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::TooMany`].
    pub fn check_message(&self, images: usize) -> Result<(), AttachmentError> {
        if images > self.max_images_per_message {
            let most = count(self.max_images_per_message);
            return refuse(
                AttachmentErrorKind::TooMany,
                format!("A message can have at most {most}."),
            );
        }
        Ok(())
    }

    /// The images a chat holds and those a message adds: every one of them
    /// goes out with each request.
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::TooMany`] or
    /// [`AttachmentErrorKind::TotalTooLarge`].
    pub fn check_chat<'a>(
        &self,
        held: &'a [ImageRef],
        added: impl ExactSizeIterator<Item = &'a ImageRef>,
    ) -> Result<(), AttachmentError> {
        if held.len() + added.len() > self.max_images_per_chat {
            return refuse(
                AttachmentErrorKind::TooMany,
                format!(
                    "A chat can have at most {}, and this one has {}. Start a new chat to send \
                     more.",
                    count(self.max_images_per_chat),
                    held.len()
                ),
            );
        }
        let bytes = held
            .iter()
            .chain(added)
            .fold(0_u64, |total, image| total.saturating_add(image.bytes));
        if bytes > self.max_chat_image_bytes {
            let most = size(self.max_chat_image_bytes);
            return refuse(
                AttachmentErrorKind::TotalTooLarge,
                format!(
                    "The images in a chat can add up to at most {most}. Start a new chat to send \
                     more."
                ),
            );
        }
        Ok(())
    }

    /// What to tell the sender of a request too large to read, so that its
    /// images can't be counted.
    pub fn too_large_message(&self) -> String {
        format!(
            "The images in a message can add up to at most {}.",
            size(self.max_message_bytes())
        )
    }

    /// The most image bytes one message can have and pass every check here.
    fn max_message_bytes(&self) -> u64 {
        let images = self.max_images_per_message.min(self.max_images_per_chat) as u64;
        images
            .saturating_mul(self.max_image_bytes)
            .min(self.max_chat_image_bytes)
    }

    /// The most base64 one message's images can take: 4 characters for every 3
    /// bytes, with up to 4 more for each image's end.
    pub fn max_message_base64(&self) -> u64 {
        let images = self.max_images_per_message as u64;
        (self.max_message_bytes().div_ceil(3))
            .saturating_add(images)
            .saturating_mul(4)
    }
}

fn refuse(kind: AttachmentErrorKind, message: String) -> Result<(), AttachmentError> {
    Err(AttachmentError::new(kind, message))
}

/// "1 image", "20 images".
fn count(images: usize) -> String {
    format!("{images} image{}", if images == 1 { "" } else { "s" })
}

/// A limit in bytes as a person reads it, rounded down: "7.5 MB".
fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => {
            let tenths = bytes / 100_000;
            match tenths % 10 {
                0 => format!("{} MB", tenths / 10),
                tenth => format!("{}.{tenth} MB", tenths / 10),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn a_limit_is_written_for_a_person_and_never_rounded_up() {
        for (bytes, text) in [
            (999, "999 bytes"),
            (1_999, "1 KB"),
            (999_999, "999 KB"),
            (1_000_000, "1 MB"),
            (7_500_000, "7.5 MB"),
            (15_728_640, "15.7 MB"),
            (20_000_000, "20 MB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }
}
