//! Play This Life's delegated access, on Karaka's service-token contract
//! (`docs/service-tokens.md`): the application admits each browser request
//! before any inference, and the grant it returns for a prompt is what
//! that request's tool calls carry. (Play This Life:
//! `karaka/plugins/delegated-access/index.mjs`.)
//!
//! This step has:
//!
//! - **admission** (`admission.rs`): the `admission` token in
//!   `Authorization`, the browser's credential in
//!   `X-Karaka-User-Credential`, and the answer's owner checked against the
//!   caller's;
//! - **the grants** (`grants.rs`), kept per owner, chat and request until
//!   they expire, provided as [`Grants`] for the tool calls;
//! - **the routes** (`routes.rs`): `GET /v1/delegated-access`, the
//!   application's probe behind its `delegated-access` token, and
//!   `POST /karaka/browser/applicationCreate` and
//!   `…/applicationPrompt`, admitted, then run through application-http's
//!   [`ApplicationChats`]. Their exact paths take precedence over
//!   application-http's browser prefix.
//!
//! Not yet: the grant on tool calls, the browser chat stream
//! (`/karaka/browser/chat`), and `/v1/health` (open-ends, "Service
//! tokens").

mod admission;
mod config;
mod failure;
mod grants;
mod routes;

pub use admission::{Admission, USER_CREDENTIAL_HEADER};
pub use config::{DelegatedAccessConfig, KEYS};
pub use failure::Failure;
pub use grants::{Grant, Grants};
pub use routes::{ADMITTED_METHODS, BODY_LIMIT, PROBE_PATH, PROTOCOL, Routes};

use std::sync::Arc;

use karaka_browser_auth::BrowserAuthentication;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_server_auth::ServiceCredentials;
use karaka_transport_http::ApplicationChats;
use karaka_webserver::{RouteKind, WebRoute, WebServer};

/// Where the plugin's lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The `delegated-access` row, under `serve`.
pub struct DelegatedAccessPlugin {
    config: DelegatedAccessConfig,
    log: Log,
}

impl DelegatedAccessPlugin {
    pub fn new(config: DelegatedAccessConfig) -> Self {
        Self {
            config,
            log: Arc::new(|_: &str| {}),
        }
    }

    /// Where the refused tokens and the browser's server failures are
    /// logged.
    pub fn on_log(self, log: Log) -> Self {
        Self { log, ..self }
    }
}

impl std::fmt::Debug for DelegatedAccessPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegatedAccessPlugin")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Plugin for DelegatedAccessPlugin {
    fn name(&self) -> &str {
        "delegated-access"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<Grants>()]
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<WebServer>(),
            PortId::of::<ApplicationChats>(),
            PortId::of::<BrowserAuthentication>(),
            PortId::of::<dyn ServiceCredentials>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let services = ctx.get::<dyn ServiceCredentials>();
        let grants = Arc::new(Grants::new());
        let routes = Arc::new(Routes {
            admission: Admission::new(
                self.config.admission_url.clone(),
                self.config.application_id.clone(),
                Arc::clone(&services),
            )?,
            config: self.config.clone(),
            grants: Arc::clone(&grants),
            chats: ctx.get::<ApplicationChats>(),
            browser: ctx.get::<BrowserAuthentication>(),
            services,
            log: Arc::clone(&self.log),
        });
        let server = ctx.get::<WebServer>();
        let probe = Arc::clone(&routes);
        let _ = server.register(WebRoute::new(
            RouteKind::Exact,
            PROBE_PATH,
            move |request| {
                let routes = Arc::clone(&probe);
                async move { Ok(routes.probe(request.method(), request.headers())) }
            },
        ))?;
        for method in ADMITTED_METHODS {
            let routes = Arc::clone(&routes);
            let _ = server.register(WebRoute::new(
                RouteKind::Exact,
                format!("/karaka/browser/{method}"),
                move |request| {
                    let routes = Arc::clone(&routes);
                    async move { Ok(routes.admitted(method, request).await) }
                },
            ))?;
        }
        ctx.provide(grants);
        Ok(())
    }
}
