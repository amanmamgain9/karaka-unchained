//! The photos in chats, on this machine's disk. (dsh:
//! `packages/attachment/attachment-local`, without its resizing.)
//!
//! - **Saving** checks the photo ([`Attachments::check`]) and writes it. It
//!   is used from there at once.
//! - **Copying.** With a lasting store ([`AttachmentBackup`]), a background
//!   task copies each photo there. Nothing waits for it. (Karaka's own, as
//!   is all that follows.)
//! - **Clearing.** The disk is then a cache: photos the lasting store has
//!   are deleted once unused for `maxAgeDays`, or to keep under `maxBytes`,
//!   and read back when needed. Without a lasting store nothing is deleted,
//!   as in dsh.
//!
//! `folder.rs` has the files, `worker.rs` the background task, `image.rs`
//! what is checked of a photo.
//!
//! [`Attachments::check`]: karaka_attachment::Attachments::check

mod config;
mod folder;
mod image;
mod store;
mod worker;

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use karaka_attachment::AttachmentBackup;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_model::ModelRegistry;
use tokio::time::Instant;

pub use config::{AttachmentLocalConfig, resolve_config};
pub use store::LocalAttachments;

/// Where the plugin's lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Passes on at most one line every 5 minutes, for failures that repeat.
struct Quiet {
    log: Log,
    last: Mutex<Option<Instant>>,
}

impl Quiet {
    const EVERY: Duration = Duration::from_secs(5 * 60);

    fn new(log: Log) -> Self {
        Self {
            log,
            last: Mutex::default(),
        }
    }

    fn say(&self, line: &str) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.is_none_or(|last| last.elapsed() >= Self::EVERY) {
            *last = Some(Instant::now());
            (self.log)(line);
        }
    }
}

/// The `attachment-local` row: gives the model registry the photos kept in
/// a folder.
pub struct AttachmentLocalPlugin {
    folder: PathBuf,
    config: AttachmentLocalConfig,
    backup: bool,
    log: Log,
}

impl AttachmentLocalPlugin {
    /// Photos in `config`'s folder, or in `folder` when it names none.
    pub fn new(config: AttachmentLocalConfig, folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: config.path.clone().unwrap_or_else(|| folder.into()),
            config,
            backup: false,
            log: Arc::new(|_| {}),
        }
    }

    /// Copies the photos to the runtime's [`AttachmentBackup`], which
    /// another plugin must provide.
    pub fn with_backup(mut self) -> Self {
        self.backup = true;
        self
    }

    /// Where its lines go: photos that couldn't be saved, read or copied.
    /// Without it, nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }
}

impl fmt::Debug for AttachmentLocalPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachmentLocalPlugin")
            .field("folder", &self.folder)
            .field("config", &self.config)
            .field("backup", &self.backup)
            .finish_non_exhaustive()
    }
}

impl Plugin for AttachmentLocalPlugin {
    fn name(&self) -> &str {
        "attachment-local"
    }

    fn requires(&self) -> Vec<PortId> {
        let mut ports = vec![PortId::of::<ModelRegistry>()];
        if self.backup {
            ports.push(PortId::of::<dyn AttachmentBackup>());
        }
        ports
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let backup = self.backup.then(|| ctx.get::<dyn AttachmentBackup>());
        let photos =
            LocalAttachments::open(&self.folder, &self.config, backup, Arc::clone(&self.log));
        ctx.get::<ModelRegistry>()
            .set_attachments(Arc::new(photos))?;
        Ok(())
    }
}
