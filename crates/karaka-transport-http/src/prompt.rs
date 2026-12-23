//! From a prompt's parts to the blocks a session logs, its images saved on
//! the way. (dsh: `prompt`'s `admit`,
//! `api/session-controller/src/commands.ts:313-362`.)
//!
//! It is in two steps. [`ApplicationChats::check_content`] checks all that
//! needs no chat, so the application isn't asked to admit a prompt that
//! would be refused. [`ApplicationChats::admit_content`], under the chat's
//! lock, checks the rest, saves the images, and gives the blocks. A refused
//! prompt leaves the chat as it was.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::future::try_join_all;
use karaka_agent::Agent;
use karaka_attachment::{AttachmentError, Attachments, ImageRef, SaveImage};
use karaka_session::{ContentBlock, Session};
use serde_json::{Value, json};

use crate::body::Room;
use crate::controller::ApplicationChats;
use crate::error::{ATTACHMENT_INVALID, ATTACHMENT_UNAVAILABLE, AppError};
use crate::wire::Content;

/// A prompt's content once everything that needs no chat is checked.
#[derive(Debug)]
pub struct CheckedContent {
    parts: Vec<Part>,
    /// The photos are in memory until this is dropped.
    _room: Room,
}

#[derive(Debug)]
enum Part {
    Text(String),
    Image {
        reference: Box<ImageRef>,
        image: SaveImage,
    },
}

impl CheckedContent {
    fn images(&self) -> Vec<&ImageRef> {
        let images = self.parts.iter().filter_map(|part| match part {
            Part::Text(_) => None,
            Part::Image { reference, .. } => Some(reference.as_ref()),
        });
        images.collect()
    }

    /// The content with each photo's facts in place of its data, as the
    /// application is asked to admit it: `{ type: "image", attachmentId,
    /// mediaType, bytes, width, height, name? }`.
    pub fn facts(&self) -> Value {
        let facts = self.parts.iter().map(|part| match part {
            Part::Text(text) => json!({ "type": "text", "text": text }),
            Part::Image { reference, .. } => {
                let mut fact = json!({
                    "type": "image",
                    "attachmentId": reference.attachment_id,
                    "mediaType": reference.media_type,
                    "bytes": reference.bytes,
                    "width": reference.width,
                    "height": reference.height,
                });
                if let Some(name) = &reference.name {
                    fact["name"] = json!(name);
                }
                fact
            }
        });
        facts.collect()
    }
}

impl ApplicationChats {
    /// Decodes and checks a prompt's images, each alone and all together,
    /// against every limit that needs no chat. Text passes as it is.
    ///
    /// # Errors
    ///
    /// `session/attachment-invalid`, its message written for the user.
    pub async fn check_content(
        &self,
        content: Vec<Content>,
        room: Room,
    ) -> Result<CheckedContent, AppError> {
        let is_image = |part: &&Content| matches!(part, Content::Image { .. });
        let count = content.iter().filter(is_image).count();
        if count > 0 {
            let limits = self.attachments()?.limits();
            limits.check_message(count).map_err(refused)?;
        }
        let mut checked = CheckedContent {
            parts: Vec::with_capacity(content.len()),
            _room: room,
        };
        for part in content {
            checked.parts.push(match part {
                Content::Text(text) => Part::Text(text),
                Content::Image {
                    media_type,
                    data,
                    name,
                } => {
                    let data = decode(data).await?;
                    let image = SaveImage {
                        media_type,
                        data,
                        name,
                    };
                    let reference = self.attachments()?.check(&image).await.map_err(refused)?;
                    Part::Image {
                        reference: reference.into(),
                        image,
                    }
                }
            });
        }
        if count > 0 {
            let limits = self.attachments()?.limits();
            let images = checked.images();
            limits
                .check_chat(&[], images.into_iter())
                .map_err(refused)?;
        }
        Ok(checked)
    }

    /// The blocks to log for `content`, in its order, its images saved. With
    /// no image it waits for nothing and can't fail.
    ///
    /// Call it for a request id the chat hasn't seen, and hold the chat's
    /// lock ([`KarakaIdentity::with_chat_lock`]) from before the call until
    /// the message is queued: that is what stops two prompts at once from
    /// passing a chat's limits together. (dsh: `serializeImageAdmission`.)
    ///
    /// # Errors
    ///
    /// `session/attachment-invalid` when the model reads no images or the
    /// chat has too many, its message written for the user;
    /// `session/attachment-unavailable` when they couldn't be saved.
    ///
    /// [`KarakaIdentity::with_chat_lock`]: karaka_identity::KarakaIdentity::with_chat_lock
    pub async fn admit_content(
        &self,
        agent: &Arc<dyn Agent>,
        session: &Session,
        content: &CheckedContent,
    ) -> Result<Vec<ContentBlock>, AppError> {
        let added = content.images();
        if !added.is_empty() {
            let selected = self.selection(agent);
            let info = self
                .models()
                .resolve_model_info(&selected.provider, &selected.model);
            if !info.is_ok_and(|info| info.reads_images) {
                return Err(invalid(format!(
                    "Model \"{}\" does not support image input.",
                    selected.model
                )));
            }
            let limits = self.attachments()?.limits();
            limits
                .check_chat(&session.images(), added.into_iter())
                .map_err(refused)?;
        }
        let chat = session.id().as_str();
        try_join_all(content.parts.iter().map(|part| async move {
            match part {
                Part::Text(text) => Ok(ContentBlock::text(text.clone())),
                Part::Image { image, .. } => {
                    let saved = self.attachments()?.save(chat, image.clone()).await;
                    saved.map(ContentBlock::image).map_err(refused)
                }
            }
        }))
        .await
    }

    fn attachments(&self) -> Result<Arc<dyn Attachments>, AppError> {
        self.models()
            .attachments()
            .ok_or_else(|| invalid("Image attachments are unavailable"))
    }
}

/// A photo's bytes, decoded off the async threads.
async fn decode(data: String) -> Result<Bytes, AppError> {
    tokio::task::spawn_blocking(move || karaka_jws::decode_canonical(data))
        .await
        .map_err(|error| AppError::internal(error.to_string()))?
        .map(Bytes::from)
        .ok_or_else(|| invalid("Image upload is not canonical base64."))
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::coded(ATTACHMENT_INVALID, message)
}

/// dsh calls every attachment error `session/attachment-invalid`. One that
/// can't be saved isn't the user's doing.
fn refused(error: AttachmentError) -> AppError {
    if error.is_refusal() {
        invalid(error.message)
    } else {
        AppError::coded(ATTACHMENT_UNAVAILABLE, error.message)
    }
}
