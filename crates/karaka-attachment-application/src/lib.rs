//! The photos of a chat, from the application that stores them. (Karaka's
//! own: it takes the place of dsh's `attachment-local`, which keeps images
//! in files of its own.)
//!
//! Karaka stores no photo. A prompt names the application's ids, and this
//! asks the application's one endpoint for what they are, then for their
//! bytes before each model call ([`ApplicationAttachments`]). Each request
//! carries a fresh `tools` service token with the chat's grant, so the
//! application answers only for a user who sent a message there lately, as
//! it does for a tool call. `docs/service-tokens.md`, "Images", is the
//! contract.

mod application;
mod config;

use std::fmt;
use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_model::ModelRegistry;
use karaka_server_auth::{ChatAuthority, ServiceCredentials};

pub use application::{ApplicationAttachments, Log, NO_GRANT};
pub use config::{AttachmentApplicationConfig, KEYS};

/// The `attachment-application` row: gives the model registry the
/// application's photos.
pub struct AttachmentApplicationPlugin {
    config: AttachmentApplicationConfig,
    log: Log,
}

impl AttachmentApplicationPlugin {
    pub fn new(config: AttachmentApplicationConfig) -> Self {
        Self {
            config,
            log: Arc::new(|_| {}),
        }
    }

    /// Sends the plugin's lines, each photo that couldn't be read, to `log`.
    /// Without it they go nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }
}

/// Leaves out the log, which has nothing to show.
impl fmt::Debug for AttachmentApplicationPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachmentApplicationPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Plugin for AttachmentApplicationPlugin {
    fn name(&self) -> &str {
        "attachment-application"
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<ModelRegistry>(),
            PortId::of::<dyn ServiceCredentials>(),
            PortId::of::<dyn ChatAuthority>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let attachments = ApplicationAttachments::new(
            self.config.clone(),
            ctx.get::<dyn ServiceCredentials>(),
            ctx.get::<dyn ChatAuthority>(),
        )?
        .on_log(Arc::clone(&self.log));
        ctx.get::<ModelRegistry>()
            .set_attachments(Arc::new(attachments))?;
        Ok(())
    }
}
