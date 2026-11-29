//! What the query's tests share: storage faked in memory, and events.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use karaka_session::{
    Entry, Seq, SessionEvent, SessionHeader, SessionId, SessionStore, SurfaceIntent, SurfaceOp,
    UserMessage, UserSource,
};
use karaka_session_persistence::{
    CreateOptions, FormatStatus, PersistenceError, PersistenceFuture, SessionAccess, SessionHandle,
    SessionPersistence, SessionSnapshot,
};
use karaka_session_query::SessionQuery;

pub fn id(text: &str) -> SessionId {
    SessionId::new(text)
}

pub fn header(text: &str, created_at: u64) -> SessionHeader {
    SessionHeader::new(id(text), created_at)
}

pub fn user(text: &str) -> SessionEvent {
    SessionEvent::user(UserMessage::text(text, UserSource::user(), text))
}

/// A user message in place of the surface node at `seq`.
pub fn replacing(seq: u64, text: &str) -> SessionEvent {
    SessionEvent::UserMessage {
        message: UserMessage::text(text, UserSource::user(), text),
        surface: SurfaceIntent {
            op: SurfaceOp::Replace {
                start: Seq(seq),
                end: Seq(seq),
            },
            sources: vec![Seq(seq)],
        },
    }
}

/// A log of `events`, as a live session would have written it.
pub fn log(events: Vec<SessionEvent>) -> Vec<Entry> {
    let scratch = SessionStore::new();
    let session = scratch.create(id("scratch")).unwrap();
    session.append_all(events).unwrap();
    session.events()
}

/// Storage in memory: what `list` reports, what `read` gives, and the
/// failures a test asks for.
#[derive(Default)]
pub struct Stored {
    pub sessions: Mutex<BTreeMap<SessionId, (SessionHeader, Vec<Entry>)>>,
    /// Overrides the header `list` reports for a session.
    pub listed_as: Mutex<BTreeMap<SessionId, SessionHeader>>,
    pub list_error: Mutex<Option<PersistenceError>>,
    pub read_error: Mutex<Option<PersistenceError>>,
    /// How many times `list` and `open` were called.
    pub lists: AtomicUsize,
    pub opens: AtomicUsize,
}

impl Stored {
    pub fn put(&self, header: SessionHeader, entries: Vec<Entry>) {
        self.sessions
            .lock()
            .unwrap()
            .insert(header.id.clone(), (header, entries));
    }
}

struct Handle {
    header: SessionHeader,
    entries: Vec<Entry>,
    read_error: Mutex<Option<PersistenceError>>,
}

pub fn refused<T: Send + 'static>() -> PersistenceFuture<'static, T> {
    Box::pin(async { Err(PersistenceError::Other("not in the fake".into())) })
}

impl SessionPersistence for Stored {
    fn create(
        &self,
        _: SessionHeader,
        _: CreateOptions,
    ) -> PersistenceFuture<'_, Box<dyn SessionHandle>> {
        refused()
    }

    fn open<'a>(
        &'a self,
        id: &'a SessionId,
        access: SessionAccess,
    ) -> PersistenceFuture<'a, Box<dyn SessionHandle>> {
        assert_eq!(access, SessionAccess::Read, "the query only reads");
        self.opens.fetch_add(1, Ordering::Relaxed);
        let found = self.sessions.lock().unwrap().get(id).cloned();
        let read_error = self.read_error.lock().unwrap().take();
        Box::pin(async move {
            let (header, entries) = found.ok_or(PersistenceError::NotFound(id.clone()))?;
            Ok(Box::new(Handle {
                header,
                entries,
                read_error: Mutex::new(read_error),
            }) as Box<dyn SessionHandle>)
        })
    }

    fn stat<'a>(&'a self, _: &'a SessionId) -> PersistenceFuture<'a, Option<SessionSnapshot>> {
        refused()
    }

    fn list(&self) -> PersistenceFuture<'_, Vec<SessionSnapshot>> {
        self.lists.fetch_add(1, Ordering::Relaxed);
        let error = self.list_error.lock().unwrap().take();
        let listed_as = self.listed_as.lock().unwrap().clone();
        let snapshots = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|(header, _)| SessionSnapshot {
                header: listed_as.get(&header.id).unwrap_or(header).clone(),
                format_status: Some(FormatStatus::Current),
                revision: "1".into(),
                size_bytes: Some(1),
            })
            .collect();
        Box::pin(async move {
            match error {
                Some(error) => Err(error),
                None => Ok(snapshots),
            }
        })
    }

    fn flush(&self) -> PersistenceFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

impl SessionHandle for Handle {
    fn id(&self) -> &SessionId {
        &self.header.id
    }

    fn header(&self) -> &SessionHeader {
        &self.header
    }

    fn inherited_event_count(&self) -> u64 {
        0
    }

    fn access(&self) -> SessionAccess {
        SessionAccess::Read
    }

    fn read(&self, offset: usize, length: Option<usize>) -> PersistenceFuture<'_, Vec<Entry>> {
        assert_eq!((offset, length), (0, None), "the query reads whole logs");
        let result = match self.read_error.lock().unwrap().take() {
            Some(error) => Err(error),
            None => Ok(self.entries.clone()),
        };
        Box::pin(async move { result })
    }

    fn append(&self, _: Vec<Entry>) -> PersistenceFuture<'_, ()> {
        refused()
    }

    fn flush(&self) -> PersistenceFuture<'_, ()> {
        refused()
    }

    fn close(&self) -> PersistenceFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

pub fn query(store: &Arc<SessionStore>, stored: &Arc<Stored>) -> SessionQuery {
    SessionQuery::new(
        Arc::clone(store),
        Some(Arc::clone(stored) as Arc<dyn SessionPersistence>),
    )
}
