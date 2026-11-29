//! Sessions' events, from the live store or, cold, from storage, without
//! opening or repairing them. (dsh: `@deepseek-ai/dsh-session-query`, the
//! engine, and `@deepseek-ai/dsh-session-query-sqlite`, the service dsh's
//! base bundle mounts.)
//!
//! Ported so far:
//!
//! - `observeSession` with `projectionMode: 'none'` (`observation.ts`);
//! - the live-preferred corpus (`corpus.ts`): `listSessions`,
//!   `readSession`, `readSurface` and `listEvents`, and the batch reads
//!   (`projectMany`) the titles use;
//! - the traces and `readEvent` (`tracing.ts`, `index.ts`);
//! - the filters (`filters.ts`) over sessions and over events' text
//!   (`documents.ts`, `extraction.ts`);
//! - the titles, folded from `session/title` events (`readTitle`,
//!   `readTitleSnapshot`, `readTitleSnapshots`; dsh's `foldSessionTitle`);
//! - `session-query-sqlite`'s config as dsh's base bundle and Karaka's
//!   TypeScript profile mount it, `openAt: never`, under which search is
//!   refused (`assert_search_enabled`) and SQLite is never opened.
//!
//! Still to port: full-text search, its cursors and the SQLite index it
//! needs; cancellation; and the cache of cold preparations.

mod config;
mod corpus;
mod filters;
mod title;
mod tracing;

pub use config::{
    DEFAULT_LIMIT, MAX_LIMIT, OpenAt, PERSISTED_READ_CONCURRENCY, PREPARED_SESSION_CACHE_SIZE,
    READ_WINDOW_MAX, SNIPPET_CHARS, SessionQueryConfig, resolve_config,
};
pub use filters::{Availability, EventFilter, Range, SessionFilter, compile_text_filter};
pub use title::{SessionTitleModel, SessionTitleSnapshot, SessionTitleSource, fold_title};
pub use tracing::{
    Lineage, SessionEventDocument, SessionEventTrace, SessionLineageNode, SessionLineageTrace,
    event_text,
};

use std::fmt;
use std::sync::Arc;

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_session::{Entry, Seq, SessionHeader, SessionId, SessionLog, SessionStore, Time};
use karaka_session_persistence::{
    FormatStatus, PersistenceError, SessionAccess, SessionPersistence,
};

/// What one observation saw. (dsh: `SessionObservation`.)
#[derive(Clone, Debug, PartialEq)]
pub struct ObservedSession {
    pub header: SessionHeader,
    pub events: Vec<Entry>,
    /// Read from the live store, rather than from storage.
    pub live: bool,
}

/// One session in the corpus, and where it is. (dsh: `SessionRecord`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub header: SessionHeader,
    /// The live store has it.
    pub live: bool,
    /// Storage lists it, a session created and not yet written included.
    pub persisted: bool,
    /// `Current` for a live session; else what storage said, if anything.
    pub format_status: Option<FormatStatus>,
}

/// One session's whole log, checked by replaying it. (dsh:
/// `SessionLogSnapshot`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLogSnapshot {
    pub session: SessionHeader,
    pub inherited_event_count: u64,
    /// A cold log's interrupted last turn comes closed, in memory only.
    pub events: Vec<Entry>,
}

/// What the model sees of one session. (dsh: `SessionSurfaceSnapshot`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSurfaceSnapshot {
    pub session: SessionHeader,
    pub inherited_event_count: u64,
    /// The last seq the read saw; `None` for an empty log.
    pub captured_through_seq: Option<Seq>,
    /// The surface's events, in the order the model sees them.
    pub events: Vec<Entry>,
}

/// Where an event sits in the surface. (dsh: `SessionEventSurface`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventSurface {
    /// On the surface now. (dsh: `'current'`.)
    Current,
    /// Was on it, until a replacement took it out. (dsh: `'shadowed'`.)
    Shadowed,
    /// Never on it: lifecycle and plugin records. (dsh: `'log-only'`.)
    LogOnly,
}

impl EventSurface {
    /// dsh's word for it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Shadowed => "shadowed",
            Self::LogOnly => "log-only",
        }
    }
}

/// One event, without its data. (dsh: `SessionEventRecord`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEventRecord {
    pub session_id: SessionId,
    pub seq: Seq,
    /// The event's `type`.
    pub event_type: String,
    pub time: Time,
    pub surface: EventSurface,
}

/// A session's title, with the header read beside it. (dsh:
/// `SessionTitleObservation`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTitleObservation {
    pub session: SessionHeader,
    /// `None` when the log has no title.
    pub title: Option<SessionTitleSnapshot>,
}

/// Which event to read, and how many raw events around it. (dsh:
/// `SessionEventReadRequest`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEventReadRequest {
    pub session_id: SessionId,
    pub seq: Seq,
    /// Events before the target; none when `None`.
    pub before: Option<u64>,
    /// Events after it; none when `None`.
    pub after: Option<u64>,
}

/// One whole event and the raw events around it. (dsh:
/// `SessionEventWindow`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEventWindow {
    pub session: SessionHeader,
    pub inherited_event_count: u64,
    pub target: Entry,
    /// From `start_seq` through `end_seq`, the target among them.
    pub events: Vec<Entry>,
    pub start_seq: Seq,
    pub end_seq: Seq,
}

/// Why a session can't be read. (dsh: `SessionQueryError`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionQueryError {
    pub message: String,
    pub code: &'static str,
}

impl fmt::Display for SessionQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionQueryError {}

/// The port. (dsh: the `sessionQuery` service.)
pub struct SessionQuery {
    store: Arc<SessionStore>,
    persistence: Option<Arc<dyn SessionPersistence>>,
    config: SessionQueryConfig,
}

impl SessionQuery {
    /// Over `store` and, if given, storage, with dsh's base bundle's config.
    pub fn new(store: Arc<SessionStore>, persistence: Option<Arc<dyn SessionPersistence>>) -> Self {
        Self::with_config(store, persistence, SessionQueryConfig::default())
    }

    pub fn with_config(
        store: Arc<SessionStore>,
        persistence: Option<Arc<dyn SessionPersistence>>,
        config: SessionQueryConfig,
    ) -> Self {
        Self {
            store,
            persistence,
            config,
        }
    }

    /// The config it was given.
    pub fn config(&self) -> &SessionQueryConfig {
        &self.config
    }

    /// Every session, live and stored, newest first, then by id; a live
    /// session over its stored copy. (dsh: `listSessions`.)
    ///
    /// # Errors
    ///
    /// In dsh's words: `session persistence listing failed: …`
    /// (`SESSION_QUERY_PERSISTENCE_FAILED`), or `session source headers
    /// conflict for session "x"` (`SESSION_QUERY_SOURCE_CONFLICT`) when the
    /// live and stored headers can't be the same session.
    pub async fn list_sessions(&self) -> Result<Vec<SessionRecord>, SessionQueryError> {
        corpus::list_sessions(&self.store, self.persistence.as_deref()).await
    }

    /// One session's whole log, checked by replaying it, without making it
    /// live. (dsh: `readSession`.)
    ///
    /// # Errors
    ///
    /// Those of [`list_events`](Self::list_events)'s read, and a log that
    /// doesn't replay, in the log's own words
    /// (`SESSION_QUERY_INVALID_SURFACE`).
    pub async fn read_session(
        &self,
        id: &SessionId,
    ) -> Result<SessionLogSnapshot, SessionQueryError> {
        let loaded = self.load(id).await?;
        SessionLog::restore(loaded.events.iter().cloned()).map_err(|error| SessionQueryError {
            message: error.to_string(),
            code: "SESSION_QUERY_INVALID_SURFACE",
        })?;
        Ok(SessionLogSnapshot {
            session: loaded.header,
            inherited_event_count: loaded.inherited_event_count,
            events: loaded.events,
        })
    }

    /// What the model sees of one session, from one read. (dsh:
    /// `readSurface`.)
    ///
    /// # Errors
    ///
    /// Those of [`list_events`](Self::list_events).
    pub async fn read_surface(
        &self,
        id: &SessionId,
    ) -> Result<SessionSurfaceSnapshot, SessionQueryError> {
        let loaded = self.load(id).await?;
        let log = tracing::analyze(id, &loaded.events)?.log;
        let captured_through_seq = loaded.events.last().map(|entry| entry.seq);
        let events = log
            .surface_nodes()
            .iter()
            .map(|seq| log.events()[seq.0 as usize].clone())
            .collect();
        Ok(SessionSurfaceSnapshot {
            session: loaded.header,
            inherited_event_count: loaded.inherited_event_count,
            captured_through_seq,
            events,
        })
    }

    /// Every event of one session, without its data, in seq order. (dsh:
    /// `listEvents`.)
    ///
    /// # Errors
    ///
    /// In dsh's words: `session "x" not found`
    /// (`SESSION_QUERY_SESSION_NOT_FOUND`); `session persistence listing
    /// failed: …` or `failed to read stored session "x": …`
    /// (`SESSION_QUERY_PERSISTENCE_FAILED`); `stored session "x" is corrupt:
    /// …` (`SESSION_QUERY_CORRUPT_SESSION`); `session source headers
    /// conflict for session "x"` (`SESSION_QUERY_SOURCE_CONFLICT`); and
    /// `invalid session surface: …` (`SESSION_QUERY_INVALID_SURFACE`).
    pub async fn list_events(
        &self,
        id: &SessionId,
    ) -> Result<Vec<SessionEventRecord>, SessionQueryError> {
        let loaded = self.load(id).await?;
        Ok(tracing::analyze(id, &loaded.events)?.records)
    }

    /// The sessions every filter accepts, newest first. (dsh:
    /// `filterSessions`.)
    ///
    /// # Errors
    ///
    /// A `CreatedAt` range dsh refuses, before anything is read, in its
    /// words (`session created-at filter from must be finite`,
    /// `SESSION_QUERY_INVALID_FILTER`); and those of
    /// [`list_sessions`](Self::list_sessions).
    pub async fn filter_sessions(
        &self,
        filters: &[SessionFilter],
    ) -> Result<Vec<SessionRecord>, SessionQueryError> {
        filters::check_session_filters(filters)?;
        Ok(filters::filter_sessions(
            self.list_sessions().await?,
            filters,
        ))
    }

    /// One session's events that have text, with it, that every filter
    /// accepts, in seq order. (dsh: `filterEvents`.)
    ///
    /// # Errors
    ///
    /// A `Seq` or `Time` range dsh refuses, before anything is read; those
    /// of [`list_events`](Self::list_events); and, after the read, text
    /// with nothing but whitespace (`session text filter must contain
    /// non-whitespace text`, `SESSION_QUERY_INVALID_FILTER`).
    pub async fn filter_events(
        &self,
        id: &SessionId,
        filters: &[EventFilter],
    ) -> Result<Vec<SessionEventDocument>, SessionQueryError> {
        filters::check_event_filters(filters)?;
        let loaded = self.load(id).await?;
        filters::filter_events(tracing::documents(id, &loaded.events)?, filters)
    }

    /// The latest title of one session, or `None` without one. (dsh:
    /// `readTitle`.)
    ///
    /// # Errors
    ///
    /// Those of [`read_title_snapshot`](Self::read_title_snapshot).
    pub async fn read_title(
        &self,
        id: &SessionId,
    ) -> Result<Option<SessionTitleSnapshot>, SessionQueryError> {
        Ok(self.read_title_snapshot(id).await?.title)
    }

    /// The latest title of one session, with the header read beside it.
    /// (dsh: `readTitleSnapshot`.)
    ///
    /// # Errors
    ///
    /// Those of the session's read (see [`list_events`](Self::list_events)),
    /// and a malformed `session/title` event (see [`fold_title`]).
    pub async fn read_title_snapshot(
        &self,
        id: &SessionId,
    ) -> Result<SessionTitleObservation, SessionQueryError> {
        let mut results = self.read_title_snapshots(std::slice::from_ref(id)).await;
        results.remove(0).1
    }

    /// The titles of several sessions from one storage listing, one result
    /// per unique id in first-seen order; a failure stays with its session.
    /// At most `persistedReadConcurrency` stored logs are read at once.
    /// (dsh: `readTitleSnapshots`.)
    pub async fn read_title_snapshots(
        &self,
        ids: &[SessionId],
    ) -> Vec<(
        SessionId,
        Result<SessionTitleObservation, SessionQueryError>,
    )> {
        let concurrency =
            usize::try_from(self.config.persisted_read_concurrency).unwrap_or(usize::MAX);
        corpus::project_many(
            &self.store,
            self.persistence.as_deref(),
            ids,
            concurrency,
            |source| {
                Ok(SessionTitleObservation {
                    session: source.header.clone(),
                    title: fold_title(&source.events)?,
                })
            },
        )
        .await
    }

    /// A session's known ancestors and descendants, from one listing. (dsh:
    /// `traceSession`.)
    ///
    /// # Errors
    ///
    /// Those of [`list_sessions`](Self::list_sessions); a target the
    /// corpus doesn't have (`session "x" not found`); and a parent chain
    /// that loops (`session lineage contains a cycle at "x"`,
    /// `SESSION_QUERY_INVALID_LINEAGE`).
    pub async fn trace_session(
        &self,
        id: &SessionId,
    ) -> Result<SessionLineageTrace, SessionQueryError> {
        tracing::trace_session(&self.list_sessions().await?, id)
    }

    /// One event's replacements and the events it cites or that cite it.
    /// (dsh: `traceEvent`.)
    ///
    /// # Errors
    ///
    /// Those of [`list_events`](Self::list_events), and a seq the log
    /// doesn't have (`session "x" has no event at seq N`,
    /// `SESSION_QUERY_EVENT_NOT_FOUND`).
    pub async fn trace_event(
        &self,
        id: &SessionId,
        seq: Seq,
    ) -> Result<SessionEventTrace, SessionQueryError> {
        let loaded = self.load(id).await?;
        tracing::trace_event(id, loaded.header, &loaded.events, seq)
    }

    /// One whole event and up to `before` and `after` raw events around it.
    /// (dsh: `readEvent`.)
    ///
    /// # Errors
    ///
    /// A window wider than `readWindowMax`, before anything is read
    /// (`before must be an integer between 0 and 50`,
    /// `SESSION_QUERY_INVALID_WINDOW`); those of the session's read (see
    /// [`list_events`](Self::list_events)); and a seq the log doesn't have.
    pub async fn read_event(
        &self,
        request: &SessionEventReadRequest,
    ) -> Result<SessionEventWindow, SessionQueryError> {
        let before = self.read_window("before", request.before)?;
        let after = self.read_window("after", request.after)?;
        let id = &request.session_id;
        let seq = request.seq;
        let loaded = self.load(id).await?;
        let index = usize::try_from(seq.0)
            .ok()
            .filter(|index| {
                loaded
                    .events
                    .get(*index)
                    .is_some_and(|entry| entry.seq == seq)
            })
            .ok_or_else(|| tracing::no_event(id, seq))?;
        let start = index.saturating_sub(before);
        let end = index.saturating_add(after).min(loaded.events.len() - 1);
        Ok(SessionEventWindow {
            session: loaded.header,
            inherited_event_count: loaded.inherited_event_count,
            target: loaded.events[index].clone(),
            start_seq: loaded.events[start].seq,
            end_seq: loaded.events[end].seq,
            events: loaded.events[start..=end].to_vec(),
        })
    }

    /// dsh's `_readWindow`.
    fn read_window(&self, name: &str, value: Option<u64>) -> Result<usize, SessionQueryError> {
        let max = self.config.read_window_max;
        match value {
            None => Ok(0),
            Some(value) if value <= max => Ok(usize::try_from(value).unwrap_or(usize::MAX)),
            Some(_) => Err(SessionQueryError {
                message: format!("{name} must be an integer between 0 and {max}"),
                code: "SESSION_QUERY_INVALID_WINDOW",
            }),
        }
    }

    /// Full-text search's first check. Under `openAt: never`, the only
    /// `openAt` Karaka starts with, it always refuses. (dsh:
    /// `_assertSearchEnabled`, which `searchSessions` and `searchEvents`
    /// call before reading their request.)
    ///
    /// # Errors
    ///
    /// `session search is disabled: this deployment configures the
    /// session-query index with openAt "never"`
    /// (`SESSION_QUERY_SEARCH_DISABLED`).
    pub fn assert_search_enabled(&self) -> Result<(), SessionQueryError> {
        if self.config.open_at != OpenAt::Never {
            return Ok(());
        }
        Err(SessionQueryError {
            message: "session search is disabled: this deployment configures the session-query \
                      index with openAt \"never\""
                .into(),
            code: "SESSION_QUERY_SEARCH_DISABLED",
        })
    }

    async fn load(&self, id: &SessionId) -> Result<corpus::LogicalSession, SessionQueryError> {
        corpus::load(&self.store, self.persistence.as_deref(), id).await
    }

    /// The session `id`, live first, else stored. (dsh: `observeSession`,
    /// live-preferred.)
    ///
    /// # Errors
    ///
    /// In dsh's words: `session "x" not found`
    /// (`SESSION_QUERY_SESSION_NOT_FOUND`), or `failed to observe session
    /// "x": …` (`SESSION_QUERY_PERSISTENCE_FAILED`).
    pub async fn observe_session(
        &self,
        id: &SessionId,
    ) -> Result<ObservedSession, SessionQueryError> {
        if let Some(session) = self.store.get(id) {
            return Ok(ObservedSession {
                header: session.header().clone(),
                events: session.events(),
                live: true,
            });
        }
        let not_found = || corpus::not_found(id);
        let failed = |error: PersistenceError| SessionQueryError {
            message: format!("failed to observe session \"{id}\": {error}"),
            code: "SESSION_QUERY_PERSISTENCE_FAILED",
        };
        let Some(persistence) = &self.persistence else {
            return Err(not_found());
        };
        let handle = match persistence.open(id, SessionAccess::Read).await {
            Ok(handle) => handle,
            Err(PersistenceError::NotFound(_)) => {
                // Attached meanwhile: the live store is the fresher source.
                return match self.store.get(id) {
                    Some(session) => Ok(ObservedSession {
                        header: session.header().clone(),
                        events: session.events(),
                        live: true,
                    }),
                    None => Err(not_found()),
                };
            }
            Err(error) => return Err(failed(error)),
        };
        let header = handle.header().clone();
        let read = handle.read(0, None).await;
        let _ = handle.close().await;
        Ok(ObservedSession {
            header,
            events: read.map_err(failed)?,
            live: false,
        })
    }
}

impl fmt::Debug for SessionQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionQuery")
            .field("persistence", &self.persistence.is_some())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Provides [`SessionQuery`] over the store and, with
/// [`with_persistence`](Self::with_persistence), storage. (dsh: the
/// `session-query-sqlite` row.)
#[derive(Debug, Default)]
pub struct SessionQueryPlugin {
    persistence: bool,
    config: SessionQueryConfig,
}

impl SessionQueryPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_persistence() -> Self {
        Self {
            persistence: true,
            ..Self::default()
        }
    }

    /// The row's config, from [`resolve_config`]; dsh's base bundle's
    /// without it.
    #[must_use]
    pub fn config(mut self, config: SessionQueryConfig) -> Self {
        self.config = config;
        self
    }
}

impl Plugin for SessionQueryPlugin {
    fn name(&self) -> &str {
        "session-query"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<SessionQuery>()]
    }

    fn requires(&self) -> Vec<PortId> {
        let mut ports = vec![PortId::of::<SessionStore>()];
        if self.persistence {
            ports.push(PortId::of::<dyn SessionPersistence>());
        }
        ports
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let persistence = self
            .persistence
            .then(|| ctx.get::<dyn SessionPersistence>());
        ctx.provide(Arc::new(SessionQuery::with_config(
            ctx.get::<SessionStore>(),
            persistence,
            self.config.clone(),
        )));
        Ok(())
    }
}
