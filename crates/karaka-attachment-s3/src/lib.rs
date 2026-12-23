//! The lasting copy of each photo, in any store that speaks S3: Supabase
//! Storage first. (Karaka's own: dsh keeps photos on local disk alone.)
//!
//! [`S3Backup`] implements [`AttachmentBackup`] with two requests, `PUT` and
//! `GET` of `<endpoint>/<bucket>/<prefix>/<key>`. Each is signed with access
//! keys resolved for that request, so a rotated key needs no restart.
//! [`AttachmentS3Plugin`] provides it.
//!
//! - `config.rs`: the `attachment-s3` row's config.
//! - `signature.rs`: AWS Signature Version 4, and the encoding of a path.
//! - `store.rs`: the two requests, and what each answer means.

mod config;
mod signature;
mod store;

use std::sync::Arc;

use karaka_attachment::AttachmentBackup;
use karaka_credentials::Credentials;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

pub use config::{AttachmentS3Config, KEYS};
pub use store::{Clock, S3Backup};

/// The `attachment-s3` row: provides [`AttachmentBackup`].
#[derive(Debug)]
pub struct AttachmentS3Plugin {
    config: AttachmentS3Config,
}

impl AttachmentS3Plugin {
    pub fn new(config: AttachmentS3Config) -> Self {
        Self { config }
    }
}

impl Plugin for AttachmentS3Plugin {
    fn name(&self) -> &str {
        "attachment-s3"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn AttachmentBackup>()]
    }

    fn requires(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn Credentials>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let backup = S3Backup::new(self.config.clone(), ctx.get::<dyn Credentials>())?;
        ctx.provide::<dyn AttachmentBackup>(Arc::new(backup));
        Ok(())
    }
}
