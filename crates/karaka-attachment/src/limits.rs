/// What a prompt's images must stay within, for whoever admits a prompt to
/// check. (dsh: `ImageAttachmentLimits`, `attachment/src/types.ts:74-82`,
/// with the defaults in `attachment-local/src/index.ts:33-42`.)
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
