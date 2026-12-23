use std::fmt;

use bytes::Bytes;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::{AttachmentError, AttachmentErrorKind};

/// The image formats a chat can hold, the four every provider here reads.
/// (dsh: `ImageMediaType`, `attachment/src/types.ts:8`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/gif")]
    Gif,
}

impl ImageMediaType {
    /// The MIME type, such as `image/png`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    /// The type a MIME type names, if it is one of these.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Png, Self::Jpeg, Self::Webp, Self::Gif]
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }

    /// What `data` is by the signature it starts with, or `None` for
    /// anything else.
    pub fn detect(data: &[u8]) -> Option<Self> {
        match data {
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some(Self::Png),
            [0xFF, 0xD8, 0xFF, ..] => Some(Self::Jpeg),
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Some(Self::Webp),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(Self::Gif),
            _ => None,
        }
    }
}

/// What a session log stores of a photo: which one, and its facts, never its
/// bytes. (dsh v4: `ImageAttachmentRef`, `attachment/src/types.ts:11-32`,
/// field for field.)
///
/// It reads and writes back the same JSON. A field with the wrong type, a
/// `null` included, is refused rather than dropped, so whoever reads a log
/// can keep such a block as it was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    /// `sha256:` and the bytes' hash, in lower-case hex.
    pub attachment_id: String,
    pub media_type: ImageMediaType,
    /// The file's size.
    pub bytes: u64,
    /// In pixels, as is the height.
    pub width: u32,
    pub height: u32,
    /// The file's name, to show.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "not_null"
    )]
    pub name: Option<String>,
    /// The photo's size before dsh shrank it. Karaka never sets it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "not_null"
    )]
    pub original_dimensions: Option<ImageDimensions>,
    /// The fields Karaka doesn't know, kept as they were.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ImageRef {
    /// A reference with no name and nothing extra.
    pub fn new(
        attachment_id: impl Into<String>,
        media_type: ImageMediaType,
        bytes: u64,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            attachment_id: attachment_id.into(),
            media_type,
            bytes,
            width,
            height,
            name: None,
            original_dimensions: None,
            extra: Map::new(),
        }
    }

    /// Whether this could name a photo: an id that isn't empty, and sizes
    /// above 0. (dsh checks the id's form and the sizes as it reads an
    /// image: `ensureReference`, `attachment-local/src/store.ts:39-43`, and
    /// `request-image.ts:43-46`.)
    ///
    /// # Errors
    ///
    /// [`AttachmentErrorKind::InvalidRef`], in dsh's words.
    pub fn check(&self) -> Result<(), AttachmentError> {
        let invalid = |message: String| {
            Err(AttachmentError::new(
                AttachmentErrorKind::InvalidRef,
                message,
            ))
        };
        if self.attachment_id.trim().is_empty() {
            return invalid("Attachment reference is invalid.".into());
        }
        for (name, size) in [
            ("bytes", self.bytes),
            ("width", self.width.into()),
            ("height", self.height.into()),
        ] {
            if size == 0 {
                return invalid(format!("{name} must be a positive integer."));
            }
        }
        Ok(())
    }
}

/// dsh v4: `originalDimensions`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Reads an optional field that may be absent but not `null`, which would
/// otherwise be dropped when written back.
fn not_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// A photo to check or save. (dsh: `SaveImageAttachment`.)
#[derive(Clone, PartialEq, Eq)]
pub struct SaveImage {
    /// What its sender says it is, which the bytes must agree with.
    pub media_type: ImageMediaType,
    /// Shared, so a clone copies nothing.
    pub data: Bytes,
    /// A name to show. Never used as a path.
    pub name: Option<String>,
}

/// Says how many bytes there are, as [`ImageBytes`] does.
impl fmt::Debug for SaveImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveImage")
            .field("media_type", &self.media_type)
            .field("data", &format_args!("{} bytes", self.data.len()))
            .field("name", &self.name)
            .finish()
    }
}

/// A photo as it was read, ready to send. (dsh: `StoredImageAttachment`.)
#[derive(Clone, PartialEq, Eq)]
pub struct ImageBytes {
    /// What the bytes are, which the provider is told.
    pub media_type: ImageMediaType,
    pub data: Vec<u8>,
}

/// Says how many bytes there are, so a logged request doesn't hold a photo.
impl fmt::Debug for ImageBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageBytes")
            .field("media_type", &self.media_type)
            .field("data", &format_args!("{} bytes", self.data.len()))
            .finish()
    }
}
