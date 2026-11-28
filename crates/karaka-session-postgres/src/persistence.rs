//! [`PostgresSessionPersistence`], dsh's handle contract over the store.
//! (Play This Life: `karaka/plugins/session-postgres/index.mjs`,
//! `PostgresSessionPersistence` and `PostgresSessionHandle`.)
//!
//! Unlike the JSONL backend, `create` stores the header at once: Postgres
//! commits every append atomically, so there is no first batch to publish
//! it with, and a session closed unwritten stays stored, empty.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use karaka_session::{Entry, SESSION_FORMAT_VERSION, SessionHeader, SessionId};
use karaka_session_persistence::{
    CreateOptions, MAX_SAFE_INTEGER, PersistenceError, PersistenceFuture, SessionAccess,
    SessionHandle, SessionPersistence, SessionSnapshot, assert_create_header,
    format_version_refusal, validate_stored_events, validate_stored_rows,
};
use serde_json::Value;

use crate::json::{event_json, header_json, header_of};
use crate::store::{Row, Snapshot, Store};
use crate::{ConnectOptions, Log};

/// Session storage in Postgres, in the tables Play This Life's migrations
/// make. (Play This Life: `@play-this-life/session-postgres`.)
///
/// One runtime owns the store at a time, through an advisory lock; a
/// second waits until the first stops, then takes over. Every operation
/// is one transaction on one connection, run in turn.
pub struct PostgresSessionPersistence {
    inner: Arc<Inner>,
}

struct Inner {
    store: Arc<Store>,
    /// Each session's one write handle, or the claim of a write `open`
    /// still reading it.
    writers: Mutex<HashMap<SessionId, Writer>>,
    tokens: AtomicU64,
}

enum Writer {
    Claim(u64),
    Handle(Arc<Shared>),
}

impl Writer {
    fn token(&self) -> u64 {
        match self {
            Self::Claim(token) => *token,
            Self::Handle(shared) => shared.token,
        }
    }
}

impl Inner {
    fn writers(&self) -> MutexGuard<'_, HashMap<SessionId, Writer>> {
        self.writers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn token(&self) -> u64 {
        self.tokens.fetch_add(1, Ordering::Relaxed)
    }

    /// Gives up `id`'s write ownership, if `token` still holds it.
    fn release(&self, id: &SessionId, token: u64) {
        let mut writers = self.writers();
        if writers
            .get(id)
            .is_some_and(|writer| writer.token() == token)
        {
            writers.remove(id);
        }
    }
}

impl PostgresSessionPersistence {
    /// Connects as the plugin starts: the URL and identifiers checked, the
    /// login and the tables found. It returns while another runtime may
    /// still own the store; every operation waits for the handover, and
    /// `log` hears the two lines the plugin logs about it.
    ///
    /// # Errors
    ///
    /// The plugin's refusals in its words, and what the database says.
    pub async fn connect(options: ConnectOptions, log: Log) -> Result<Self, PersistenceError> {
        Ok(Self {
            inner: Arc::new(Inner {
                store: Store::connect(options, log).await?,
                writers: Mutex::new(HashMap::new()),
                tokens: AtomicU64::new(0),
            }),
        })
    }

    /// Flushes every write handle, then closes the store, letting the lock
    /// go to a runtime waiting for it. A runtime still waiting stops
    /// waiting first. (index.mjs: its disposer.)
    ///
    /// # Errors
    ///
    /// The flush's failures; the store closes anyway.
    pub async fn close(&self) -> Result<(), PersistenceError> {
        self.inner.store.begin_closing();
        let flushed = self.flush().await;
        self.inner.store.close().await;
        flushed
    }

    fn handle(&self, shared: Arc<Shared>) -> PostgresSessionHandle {
        PostgresSessionHandle {
            shared,
            inner: Arc::clone(&self.inner),
        }
    }

    async fn create_handle(
        &self,
        header: SessionHeader,
        options: CreateOptions,
    ) -> Result<Box<dyn SessionHandle>, PersistenceError> {
        assert_create_header(&header)?;
        let inherited = options.inherited_event_count;
        if inherited > MAX_SAFE_INTEGER || (!header.is_seeded && inherited != 0) {
            return Err(PersistenceError::Other(
                "Invalid inherited event count.".into(),
            ));
        }
        let meta = header_json(&header);
        let shared = Arc::new(Shared {
            id: header.id.clone(),
            header,
            meta: meta.clone(),
            inherited_event_count: inherited,
            access: SessionAccess::Write,
            token: self.inner.token(),
            queue: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
        });
        {
            let mut writers = self.inner.writers();
            if writers.contains_key(&shared.id) {
                return Err(PersistenceError::AlreadyExists(shared.id.clone()));
            }
            writers.insert(shared.id.clone(), Writer::Handle(Arc::clone(&shared)));
        }
        // Made now, so a failed or abandoned create gives the id up.
        let handle = self.handle(Arc::clone(&shared));
        self.inner
            .store
            .materialize_header(shared.id.as_str(), meta.to_string(), inherited)
            .await?;
        Ok(Box::new(handle))
    }

    async fn open_handle(
        &self,
        id: &SessionId,
        access: SessionAccess,
    ) -> Result<Box<dyn SessionHandle>, PersistenceError> {
        let claim = match access {
            SessionAccess::Read => None,
            SessionAccess::Write => {
                let mut writers = self.inner.writers();
                if writers.contains_key(id) {
                    return Err(PersistenceError::AlreadyOwned(id.clone()));
                }
                let token = self.inner.token();
                writers.insert(id.clone(), Writer::Claim(token));
                Some(Claim {
                    inner: &self.inner,
                    id,
                    token,
                })
            }
        };
        let stored = self
            .inner
            .store
            .read(id.as_str(), 0)
            .await?
            .ok_or_else(|| PersistenceError::NotFound(id.clone()))?;
        let meta = stored.meta;
        // dsh's `assertStoredId` and `assertVersion`, on the stored header.
        let stored_id = meta.get("id").and_then(Value::as_str).unwrap_or_default();
        if stored_id != id.as_str() {
            return Err(PersistenceError::Other(format!(
                "stored session identity mismatch: requested \"{id}\", header contains \"{stored_id}\""
            )));
        }
        let version = meta.get("version").and_then(Value::as_u64);
        if version != Some(SESSION_FORMAT_VERSION) {
            return Err(PersistenceError::unsupported(
                format_version_refusal(id.as_str(), version.unwrap_or(u64::MAX)),
                None,
            ));
        }
        let header = header_of(id, &meta).map_err(PersistenceError::Other)?;
        validate_stored_events(&header, stored.events, None)?;
        let token = claim
            .as_ref()
            .map_or_else(|| self.inner.token(), |claim| claim.token);
        let shared = Arc::new(Shared {
            id: id.clone(),
            header,
            meta,
            inherited_event_count: stored.inherited_event_count,
            access,
            token,
            queue: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
        });
        if let Some(claim) = claim {
            let mut writers = self.inner.writers();
            if writers
                .get(id)
                .is_some_and(|writer| writer.token() == token)
            {
                writers.insert(id.clone(), Writer::Handle(Arc::clone(&shared)));
            }
            drop(writers);
            std::mem::forget(claim);
        }
        Ok(Box::new(self.handle(shared)))
    }

    async fn flush_all(&self) -> Result<(), PersistenceError> {
        // Every acquisition asked for before this barrier is in.
        self.inner.store.settled().await;
        let handles: Vec<Arc<Shared>> = self
            .inner
            .writers()
            .values()
            .filter_map(|writer| match writer {
                Writer::Handle(shared) => Some(Arc::clone(shared)),
                Writer::Claim(_) => None,
            })
            .collect();
        let mut errors = Vec::new();
        for shared in handles {
            if shared.closed.load(Ordering::SeqCst) {
                // A handle closing counts as flushed once it has closed.
                drop(shared.queue.lock().await);
            } else if let Err(error) = shared.flush(&self.inner.store).await {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(PersistenceError::Aggregate {
                message: "Karaka session flush failed.".into(),
                errors,
            })
        }
    }
}

/// A write `open`'s claim on its id, given up if the open fails or is
/// dropped before it has its handle.
struct Claim<'a> {
    inner: &'a Inner,
    id: &'a SessionId,
    token: u64,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.inner.release(self.id, self.token);
    }
}

/// A snapshot as the seam has it: the store keeps no format catalog or
/// size, so neither is said.
fn snapshot(id: &SessionId, stored: Snapshot) -> Result<SessionSnapshot, PersistenceError> {
    Ok(SessionSnapshot {
        header: header_of(id, &stored.meta).map_err(PersistenceError::Other)?,
        format_status: None,
        revision: stored.revision,
        size_bytes: None,
    })
}

impl SessionPersistence for PostgresSessionPersistence {
    fn create(
        &self,
        header: SessionHeader,
        options: CreateOptions,
    ) -> PersistenceFuture<'_, Box<dyn SessionHandle>> {
        Box::pin(self.create_handle(header, options))
    }

    fn open<'a>(
        &'a self,
        id: &'a SessionId,
        access: SessionAccess,
    ) -> PersistenceFuture<'a, Box<dyn SessionHandle>> {
        Box::pin(self.open_handle(id, access))
    }

    fn stat<'a>(&'a self, id: &'a SessionId) -> PersistenceFuture<'a, Option<SessionSnapshot>> {
        Box::pin(async move {
            match self.inner.store.stat(id.as_str()).await? {
                Some(stored) => Ok(Some(snapshot(id, stored)?)),
                None => Ok(None),
            }
        })
    }

    fn list(&self) -> PersistenceFuture<'_, Vec<SessionSnapshot>> {
        Box::pin(async move {
            self.inner
                .store
                .list()
                .await?
                .into_iter()
                .map(|stored| {
                    let id = SessionId::new(
                        stored
                            .meta
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    );
                    snapshot(&id, stored)
                })
                .collect()
        })
    }

    fn flush(&self) -> PersistenceFuture<'_, ()> {
        Box::pin(self.flush_all())
    }
}

impl std::fmt::Debug for PostgresSessionPersistence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let writers: Vec<SessionId> = self.inner.writers().keys().cloned().collect();
        f.debug_struct("PostgresSessionPersistence")
            .field("writers", &writers)
            .finish_non_exhaustive()
    }
}

/// What a handle and the writers' map share.
struct Shared {
    id: SessionId,
    header: SessionHeader,
    /// The header as stored, which every append checks the row against.
    meta: Value,
    inherited_event_count: u64,
    access: SessionAccess,
    token: u64,
    /// The handle's operations, one at a time, in order.
    queue: tokio::sync::Mutex<()>,
    closed: AtomicBool,
}

impl Shared {
    /// Refuses an operation on a closed handle, or a write on a read one.
    /// (index.mjs: the handle's `run`.)
    fn check(&self, operation: &'static str, write: bool) -> Result<(), PersistenceError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(PersistenceError::HandleClosed {
                id: self.id.clone(),
                operation,
            });
        }
        if write && self.access != SessionAccess::Write {
            return Err(PersistenceError::ReadOnly {
                id: self.id.clone(),
                operation,
            });
        }
        Ok(())
    }

    async fn flush(&self, store: &Arc<Store>) -> Result<(), PersistenceError> {
        self.check("flush", true)?;
        let _turn = self.queue.lock().await;
        store.barrier().await
    }
}

/// A session open in [`PostgresSessionPersistence`].
pub struct PostgresSessionHandle {
    shared: Arc<Shared>,
    inner: Arc<Inner>,
}

impl PostgresSessionHandle {
    async fn read_events(
        &self,
        offset: usize,
        length: Option<usize>,
    ) -> Result<Vec<Entry>, PersistenceError> {
        let shared = &self.shared;
        shared.check("read", false)?;
        let _turn = shared.queue.lock().await;
        let safe = |n: usize| n as u64 <= MAX_SAFE_INTEGER;
        if !safe(offset) || length.is_some_and(|length| !safe(length)) {
            return Err(PersistenceError::Other(
                "Invalid session read range.".into(),
            ));
        }
        let stored = self
            .inner
            .store
            .read(shared.id.as_str(), offset as u64)
            .await?
            .ok_or_else(|| PersistenceError::NotFound(shared.id.clone()))?;
        let mut events = stored.events;
        if let Some(length) = length {
            events.truncate(length);
        }
        validate_stored_rows(&shared.header, events, None)
    }

    async fn append_events(&self, events: Vec<Entry>) -> Result<(), PersistenceError> {
        let shared = &self.shared;
        // Checked before the batch waits its turn, as the plugin checks it.
        let rows = events
            .iter()
            .map(event_json)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                PersistenceError::Other(format!(
                    "session event batch is not losslessly JSON-serializable: {error}"
                ))
            })?;
        validate_stored_rows(&shared.header, rows.clone(), None)?;
        shared.check("append", true)?;
        let _turn = shared.queue.lock().await;
        let rows = rows
            .into_iter()
            .zip(&events)
            .map(|(row, entry)| Row {
                seq: entry.seq.0,
                text: row.to_string(),
            })
            .collect();
        self.inner
            .store
            .append_batch(shared.id.as_str(), shared.meta.clone(), rows)
            .await
    }

    async fn close_handle(&self) -> Result<(), PersistenceError> {
        let shared = &self.shared;
        if shared.closed.swap(true, Ordering::SeqCst) {
            // Already closing: done once that close is.
            drop(shared.queue.lock().await);
            return Ok(());
        }
        let _turn = shared.queue.lock().await;
        let result = match shared.access {
            SessionAccess::Write => self.inner.store.barrier().await,
            SessionAccess::Read => Ok(()),
        };
        self.inner.release(&shared.id, shared.token);
        result
    }
}

impl SessionHandle for PostgresSessionHandle {
    fn id(&self) -> &SessionId {
        &self.shared.id
    }

    fn header(&self) -> &SessionHeader {
        &self.shared.header
    }

    fn inherited_event_count(&self) -> u64 {
        self.shared.inherited_event_count
    }

    fn access(&self) -> SessionAccess {
        self.shared.access
    }

    fn read(&self, offset: usize, length: Option<usize>) -> PersistenceFuture<'_, Vec<Entry>> {
        Box::pin(self.read_events(offset, length))
    }

    fn append(&self, events: Vec<Entry>) -> PersistenceFuture<'_, ()> {
        Box::pin(self.append_events(events))
    }

    fn flush(&self) -> PersistenceFuture<'_, ()> {
        Box::pin(async move { self.shared.flush(&self.inner.store).await })
    }

    fn close(&self) -> PersistenceFuture<'_, ()> {
        Box::pin(self.close_handle())
    }

    /// None: a live event is written as soon as the write before it is
    /// done, as the plugin's handle drains on the next microtask.
    fn live_window(&self) -> Duration {
        Duration::ZERO
    }
}

impl Drop for PostgresSessionHandle {
    /// A handle dropped unclosed gives up its write ownership.
    fn drop(&mut self) {
        self.inner.release(&self.shared.id, self.shared.token);
    }
}

impl std::fmt::Debug for PostgresSessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresSessionHandle")
            .field("id", &self.shared.id)
            .field("access", &self.shared.access)
            .finish_non_exhaustive()
    }
}
