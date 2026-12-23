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
//!   application's probe behind its `delegated-access` token; `GET
//!   /v1/health`, behind its `health` token, whether session storage
//!   answers; and
//!   `POST /karaka/browser/applicationCreate` and
//!   `…/applicationPrompt`, admitted, then run through application-http's
//!   [`ApplicationChats`]. Their exact paths take precedence over
//!   application-http's browser prefix.
//!
//! - **the grant on tool calls** (`tools.rs`): each call of the
//!   application's MCP tools finds its turn's request and runs under that
//!   request's grant, so server-auth's `tools` token carries it.
//!
//! - **the browser chat** (`chat.rs`): `POST /karaka/browser/chat`, an
//!   NDJSON stream per operation: `prompt` (admitted, steering a running
//!   turn or starting one, creating the chat on its first prompt) and
//!   `attach`, each catching up from `after`; `answer`, settling an
//!   approval or question held for the browser (`interactions.rs`), and
//!   `cancel`, stopping the turn and its unread messages.
//!
//! - **a chat's authority** (`authority.rs`): the newest grant of a chat,
//!   provided as [`ChatAuthority`] for the calls Karaka makes for a chat
//!   outside its tools, such as reading its photos.

mod admission;
mod authority;
mod chat;
mod config;
mod failure;
mod grants;
mod interactions;
mod routes;
mod tools;

pub use admission::{Admission, USER_CREDENTIAL_HEADER};
pub use authority::GrantedChats;
pub use chat::{
    CHAT_PATH, ChatRequest, DEFAULT_CHAT_AGENT, KEEPALIVE, Operation, open_turn, parse_chat_request,
};
pub use config::{DelegatedAccessConfig, KEYS};
pub use failure::Failure;
pub use grants::{Grant, Grants};
pub use interactions::{APPROVAL, Cancelled, Interactions, QUESTION};
pub use routes::{
    ADMITTED_METHODS, BODY_LIMIT, HEALTH_PATH, HEALTH_SESSION, PROBE_PATH, PROTOCOL, Routes,
};
pub use tools::{NO_GRANT, NOT_OWNED, ToolAccess, turn_request_id};

use std::sync::Arc;

use karaka_agent::Agents;
use karaka_browser_auth::BrowserAuthentication;
use karaka_identity::KarakaIdentity;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_server_auth::{ChatAuthority, ServiceCredentials};
use karaka_session::SessionStore;
use karaka_session_persistence::SessionPersistence;
use karaka_tools::{ExecuteListener, PreExecuteListener, ToolRegistry};
use karaka_transport_http::{ApplicationChats, Hub};
use karaka_user_approval::{ApprovalAnswerer, ApprovalService};
use karaka_user_questions::{QuestionAnswerer, UserQuestions};
use karaka_webserver::{RouteKind, WebRoute, WebServer};

/// Where the plugin's lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The `delegated-access` row, under `serve`.
pub struct DelegatedAccessPlugin {
    config: DelegatedAccessConfig,
    /// The application's MCP servers, whose tools carry the grant.
    servers: Vec<String>,
    log: Log,
}

impl DelegatedAccessPlugin {
    pub fn new(config: DelegatedAccessConfig) -> Self {
        Self {
            config,
            servers: Vec::new(),
            log: Arc::new(|_: &str| {}),
        }
    }

    /// The application's MCP servers (`serverName`): their tools,
    /// `mcp__<server>__*`, run under their request's grant. (Play This
    /// Life: the `mcp__play_this_life__` prefix.)
    pub fn tool_servers(self, servers: Vec<String>) -> Self {
        Self { servers, ..self }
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
        vec![PortId::of::<Grants>(), PortId::of::<dyn ChatAuthority>()]
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<WebServer>(),
            PortId::of::<ApplicationChats>(),
            PortId::of::<BrowserAuthentication>(),
            PortId::of::<dyn ServiceCredentials>(),
            PortId::of::<dyn SessionPersistence>(),
            PortId::of::<ToolRegistry>(),
            PortId::of::<KarakaIdentity>(),
            PortId::of::<SessionStore>(),
            PortId::of::<Hub>(),
            PortId::of::<dyn Agents>(),
            PortId::of::<ApprovalService>(),
            PortId::of::<UserQuestions>(),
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
            persistence: ctx.get::<dyn SessionPersistence>(),
            hub: ctx.get::<Hub>(),
            agents: ctx.get::<dyn Agents>(),
            store: ctx.get::<SessionStore>(),
            identity: ctx.get::<KarakaIdentity>(),
            chat_agent: self.config.chat_agent_id.clone(),
            opened: std::sync::Mutex::default(),
            interactions: Arc::default(),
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
        let health = Arc::clone(&routes);
        let _ = server.register(WebRoute::new(
            RouteKind::Exact,
            HEALTH_PATH,
            move |request| {
                let routes = Arc::clone(&health);
                async move { Ok(routes.health(request.method(), request.headers()).await) }
            },
        ))?;
        // Approvals and questions of chats a `/chat` request opened wait
        // for the browser; at the front, as Play This Life prepends them.
        let _ = ctx
            .get::<ApprovalService>()
            .answerer_first(None, Arc::clone(&routes) as Arc<dyn ApprovalAnswerer>);
        let _ = ctx
            .get::<UserQuestions>()
            .answerer_first(None, Arc::clone(&routes) as Arc<dyn QuestionAnswerer>);
        let chat = Arc::clone(&routes);
        let _ = server.register(WebRoute::new(RouteKind::Exact, CHAT_PATH, move |request| {
            let routes = Arc::clone(&chat);
            async move { Ok(routes.chat(request).await) }
        }))?;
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
        // Both chains, at their front, for every agent: kept for the
        // runtime's life, as plugins never unload.
        if !self.servers.is_empty() {
            let access = Arc::new(ToolAccess {
                prefixes: self
                    .servers
                    .iter()
                    .map(|server| format!("mcp__{server}__"))
                    .collect(),
                grants: Arc::clone(&grants),
                identity: ctx.get::<KarakaIdentity>(),
                store: ctx.get::<SessionStore>(),
            });
            let tools = ctx.get::<ToolRegistry>();
            let _ = tools
                .on_pre_execute_first(None, Arc::clone(&access) as Arc<dyn PreExecuteListener>);
            let _ = tools.on_execute_first(None, access as Arc<dyn ExecuteListener>);
        }
        ctx.provide::<dyn ChatAuthority>(Arc::new(GrantedChats {
            grants: Arc::clone(&grants),
            identity: ctx.get::<KarakaIdentity>(),
        }));
        ctx.provide(grants);
        Ok(())
    }
}
