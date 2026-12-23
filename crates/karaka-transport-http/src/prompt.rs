//! From a prompt's parts to the blocks a session logs. (dsh: `prompt`'s
//! `admit`, `api/session-controller/src/commands.ts:313-362`, which saves
//! the images it is sent. Karaka's application has them already, and a
//! prompt names them by id.)
//!
//! Everything about an image is checked before anything is logged, so a
//! refused prompt leaves the chat as it was.

use std::sync::Arc;

use karaka_agent::Agent;
use karaka_attachment::{AttachmentError, AttachmentErrorKind, ImageLimits, ImageRef};
use karaka_session::{ContentBlock, Session};

use crate::controller::ApplicationChats;
use crate::error::{ATTACHMENT_INVALID, ATTACHMENT_UNAVAILABLE, AppError};
use crate::wire::Content;

impl ApplicationChats {
    /// The blocks to log for `content`, in its order, its images looked up
    /// and within their limits. With no image it waits for nothing and
    /// can't fail.
    ///
    /// Call it for a request id the chat hasn't seen, and hold the chat's
    /// lock ([`KarakaIdentity::with_chat_lock`]) from before the call until
    /// the message is queued: that is what stops two prompts at once from
    /// passing a chat's limits together. (dsh: `serializeImageAdmission`.)
    ///
    /// # Errors
    ///
    /// `session/attachment-invalid` when an image can't be used, its message
    /// written for the user; `session/attachment-unavailable` when the
    /// lookup may work later; and no code when the application answers
    /// something it shouldn't.
    ///
    /// [`KarakaIdentity::with_chat_lock`]: karaka_identity::KarakaIdentity::with_chat_lock
    pub async fn admit_content(
        &self,
        agent: &Arc<dyn Agent>,
        session: &Session,
        content: &[Content],
    ) -> Result<Vec<ContentBlock>, AppError> {
        let has_image = content.iter().any(|part| !matches!(part, Content::Text(_)));
        let images = if has_image {
            self.admit_images(agent, session, content).await?
        } else {
            Vec::new()
        };
        let mut images = images.into_iter();
        Ok(content
            .iter()
            .filter_map(|part| match part {
                Content::Text(text) => Some(ContentBlock::text(text.clone())),
                Content::Image { .. } | Content::InlineImage => {
                    images.next().map(ContentBlock::image)
                }
            })
            .collect())
    }

    /// The reference of each image in `content`, in order.
    async fn admit_images(
        &self,
        agent: &Arc<dyn Agent>,
        session: &Session,
        content: &[Content],
    ) -> Result<Vec<ImageRef>, AppError> {
        let Some(attachments) = self.models().attachments() else {
            return Err(invalid("Image attachments are unavailable"));
        };
        if content.contains(&Content::InlineImage) {
            return Err(invalid(
                "Send an image as its attachmentId, not as inline data.",
            ));
        }
        let selected = self.selection(agent);
        let reads_images = self
            .models()
            .resolve_model_info(&selected.provider, &selected.model)
            .is_ok_and(|info| info.reads_images);
        if !reads_images {
            return Err(invalid(format!(
                "Model \"{}\" does not support image input.",
                selected.model
            )));
        }
        let limits = attachments.limits();
        let ids: Vec<String> = content
            .iter()
            .filter_map(|part| match part {
                Content::Image { attachment_id } => Some(attachment_id.clone()),
                _ => None,
            })
            .collect();
        if ids.len() > limits.max_images_per_message {
            return Err(invalid(format!(
                "A message can have at most {}.",
                count(limits.max_images_per_message)
            )));
        }
        let images = attachments
            .lookup(session.id().as_str(), &ids)
            .await
            .map_err(lookup_failed)?;
        if images.len() != ids.len() {
            return Err(AppError::internal(
                "the image lookup answered with another number of images",
            ));
        }
        for image in &images {
            check_image(image, &limits)?;
        }
        check_chat(&session.images(), &images, &limits)?;
        Ok(images)
    }
}

/// One image against the limits on its own size.
fn check_image(image: &ImageRef, limits: &ImageLimits) -> Result<(), AppError> {
    image.check().map_err(|error| invalid(error.message))?;
    if image.bytes > limits.max_image_bytes {
        return Err(invalid(format!(
            "An image can be at most {}.",
            size(limits.max_image_bytes)
        )));
    }
    if image.width.max(image.height) > limits.max_image_dimension {
        return Err(invalid(format!(
            "An image can be at most {} pixels on each side.",
            limits.max_image_dimension
        )));
    }
    Ok(())
}

/// The images a chat holds and those a message adds, against the limits on a
/// chat: every one of them goes out with each request.
fn check_chat(held: &[ImageRef], added: &[ImageRef], limits: &ImageLimits) -> Result<(), AppError> {
    if held.len() + added.len() > limits.max_images_per_chat {
        return Err(invalid(format!(
            "A chat can have at most {}, and this one has {}. Start a new chat to send more.",
            count(limits.max_images_per_chat),
            held.len()
        )));
    }
    let bytes = held
        .iter()
        .chain(added)
        .fold(0_u64, |total, image| total.saturating_add(image.bytes));
    if bytes > limits.max_chat_image_bytes {
        return Err(invalid(format!(
            "The images in a chat can add up to at most {}. Start a new chat to send more.",
            size(limits.max_chat_image_bytes)
        )));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::coded(ATTACHMENT_INVALID, message)
}

/// dsh calls every attachment error `session/attachment-invalid`. Here the
/// application may be down, or answer wrongly, and neither is the user's
/// doing.
fn lookup_failed(error: AttachmentError) -> AppError {
    match error.kind {
        AttachmentErrorKind::NotFound => {
            invalid("An image in this message is no longer available. Attach it again.")
        }
        AttachmentErrorKind::InvalidRef => invalid(error.message),
        AttachmentErrorKind::Unavailable => AppError::coded(ATTACHMENT_UNAVAILABLE, error.message),
        AttachmentErrorKind::ReadFailed | AttachmentErrorKind::Corrupt => {
            AppError::internal(error.message)
        }
    }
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
