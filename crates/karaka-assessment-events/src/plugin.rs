//! [`AssessmentEventsPlugin`].

use std::sync::Arc;

use karaka_identity::KarakaIdentity;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_server_auth::ServiceCredentials;
use karaka_session::SessionStore;
use karaka_session_postgres::{PostgresConfig, Tls};
use karaka_tools::ToolRegistry;
use karaka_webserver::{RouteKind, WebRoute, WebServer};

use crate::push::SavePush;
use crate::routes::{BROWSER_PATH, Routes, WORK_PATH};
use crate::{AssessmentEventsConfig, EventsVerifier, Log, Streams, doorbell};

/// Looks one environment variable up.
pub type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Play This Life's assessment events: the save tool's push, always, and
/// with [`serving`](Self::serving), the two routes and the doorbell their
/// workers hear. It provides [`Streams`]. (Play This Life: the
/// `assessment-events` row.)
pub struct AssessmentEventsPlugin {
    config: AssessmentEventsConfig,
    serving: bool,
    lookup: Lookup,
    log: Log,
}

impl AssessmentEventsPlugin {
    /// The plugin, reading `KARAKA_BROWSER_PUBLIC_KEY`, the database URL
    /// and its CA from the process environment.
    pub fn new(config: AssessmentEventsConfig) -> Self {
        Self {
            config,
            serving: false,
            lookup: Arc::new(|name| std::env::var(name).ok()),
            log: Arc::new(|_| {}),
        }
    }

    /// With the routes, on the runtime's webserver, and the doorbell.
    pub fn serving(self) -> Self {
        Self {
            serving: true,
            ..self
        }
    }

    /// Reads the environment through `lookup` instead; for tests.
    pub fn with_lookup(self, lookup: Lookup) -> Self {
        Self { lookup, ..self }
    }

    /// Where its failure lines go. (The plugin's `console.error`.)
    pub fn on_log(self, log: Log) -> Self {
        Self { log, ..self }
    }
}

impl std::fmt::Debug for AssessmentEventsPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssessmentEventsPlugin")
            .field("config", &self.config)
            .field("serving", &self.serving)
            .finish_non_exhaustive()
    }
}

impl Plugin for AssessmentEventsPlugin {
    fn name(&self) -> &str {
        "assessment-events"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<Streams>()]
    }

    fn requires(&self) -> Vec<PortId> {
        let mut ports = vec![
            PortId::of::<ToolRegistry>(),
            PortId::of::<SessionStore>(),
            PortId::of::<KarakaIdentity>(),
        ];
        if self.serving {
            ports.push(PortId::of::<WebServer>());
            ports.push(PortId::of::<dyn ServiceCredentials>());
        }
        ports
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let streams = Streams::new();
        // The save tool's push, whatever the command.
        let _ = ctx.get::<ToolRegistry>().on_execute(
            None,
            Arc::new(SavePush {
                streams: Arc::clone(&streams),
                store: ctx.get::<SessionStore>(),
                identity: ctx.get::<KarakaIdentity>(),
                log: Arc::clone(&self.log),
            }),
        );
        if self.serving {
            let verifier = EventsVerifier::new(
                &self.config,
                (self.lookup)("KARAKA_BROWSER_PUBLIC_KEY").as_deref(),
            )?;
            let routes = Arc::new(Routes::new(
                Arc::clone(&streams),
                self.config.origins.clone(),
                verifier,
                ctx.get::<dyn ServiceCredentials>(),
                self.config.application_id.clone(),
                Arc::clone(&self.log),
            ));
            let server = ctx.get::<WebServer>();
            let work = Arc::clone(&routes);
            let _ =
                server.register(WebRoute::new(RouteKind::Exact, WORK_PATH, move |request| {
                    let routes = Arc::clone(&work);
                    async move { Ok(routes.work(request.method(), request.headers()).await) }
                }))?;
            let browser = Arc::clone(&routes);
            let _ = server.register(WebRoute::new(
                RouteKind::Exact,
                BROWSER_PATH,
                move |request| {
                    let routes = Arc::clone(&browser);
                    async move { Ok(routes.browser(request.method(), request.headers())) }
                },
            ))?;
            // The doorbell, when there is a database to listen to.
            if let Some(url) =
                (self.lookup)(&self.config.url_environment).filter(|url| !url.is_empty())
            {
                let postgres = PostgresConfig {
                    url_environment: self.config.url_environment.clone(),
                    ca_file: self.config.ca_file.clone(),
                    ssl: self.config.ssl,
                    ..PostgresConfig::default()
                };
                let lookup = Arc::clone(&self.lookup);
                let options = postgres.connect_options(|name| lookup(name))?;
                karaka_session_postgres::connection::check_url(&url, &options.tls)?;
                let tls: Tls = options.tls;
                doorbell::ring(Arc::clone(&streams), url, tls, Arc::clone(&self.log));
            }
        }
        ctx.provide(streams);
        Ok(())
    }
}
