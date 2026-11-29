//! The live-preferred corpus: listing, reading a log, its surface and its
//! event records, as dsh's `session-query` does (`corpus.ts`,
//! `tracing.ts`). Storage is a fake in memory; nothing touches disk.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use karaka_session::{
    Entry, Seq, SessionEvent, SessionHeader, SessionId, SessionStore, SurfaceIntent, SurfaceOp,
    UserMessage, UserSource, interrupted_turn_closers,
};
use karaka_session_persistence::{
    CreateOptions, FormatStatus, PersistenceError, PersistenceFuture, SessionAccess, SessionHandle,
    SessionPersistence, SessionSnapshot,
};
use karaka_session_query::{EventSurface, SessionQuery, SessionQueryConfig};

fn id(text: &str) -> SessionId {
    SessionId::new(text)
}

fn header(text: &str, created_at: u64) -> SessionHeader {
    SessionHeader::new(id(text), created_at)
}

fn user(text: &str) -> SessionEvent {
    SessionEvent::user(UserMessage::text(text, UserSource::user(), text))
}

/// A user message in place of the surface node at `seq`.
fn replacing(seq: u64, text: &str) -> SessionEvent {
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
fn log(events: Vec<SessionEvent>) -> Vec<Entry> {
    let scratch = SessionStore::new();
    let session = scratch.create(id("scratch")).unwrap();
    session.append_all(events).unwrap();
    session.events()
}

/// Storage in memory: what `list` reports, what `read` gives, and the
/// failures a test asks for.
#[derive(Default)]
struct Stored {
    sessions: Mutex<BTreeMap<SessionId, (SessionHeader, Vec<Entry>)>>,
    /// Overrides the header `list` reports for a session.
    listed_as: Mutex<BTreeMap<SessionId, SessionHeader>>,
    list_error: Mutex<Option<PersistenceError>>,
    read_error: Mutex<Option<PersistenceError>>,
}

impl Stored {
    fn put(&self, header: SessionHeader, entries: Vec<Entry>) {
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

fn refused<T: Send + 'static>() -> PersistenceFuture<'static, T> {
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

fn query(store: &Arc<SessionStore>, stored: &Arc<Stored>) -> SessionQuery {
    SessionQuery::new(
        Arc::clone(store),
        Some(Arc::clone(stored) as Arc<dyn SessionPersistence>),
    )
}

#[tokio::test]
async fn listing_prefers_live_sessions_and_orders_newest_first_then_by_id() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    stored.put(header("old", 10), Vec::new());
    stored.put(header("both", 20), Vec::new());
    store.create_with(header("both", 20)).unwrap();
    store.create_with(header("b-live", 30)).unwrap();
    store.create_with(header("a-live", 30)).unwrap();

    let records = query(&store, &stored).list_sessions().await.unwrap();
    let seen: Vec<_> = records
        .iter()
        .map(|record| (record.header.id.as_str(), record.live, record.persisted))
        .collect();
    assert_eq!(
        seen,
        [
            ("a-live", true, false),
            ("b-live", true, false),
            ("both", true, true),
            ("old", false, true),
        ]
    );
    assert!(
        records
            .iter()
            .all(|record| record.format_status == Some(FormatStatus::Current))
    );

    // Without storage, only the live ones.
    let live_only = SessionQuery::new(Arc::clone(&store), None)
        .list_sessions()
        .await
        .unwrap();
    assert_eq!(live_only.len(), 3);
}

#[tokio::test]
async fn listing_refuses_a_live_header_that_conflicts_with_the_stored_one() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    stored.put(header("chat", 20), Vec::new());
    store.create_with(header("chat", 21)).unwrap();
    let error = query(&store, &stored).list_sessions().await.unwrap_err();
    assert_eq!(
        error.message,
        "session source headers conflict for session \"chat\""
    );
    assert_eq!(error.code, "SESSION_QUERY_SOURCE_CONFLICT");
}

#[tokio::test]
async fn a_failed_listing_is_said_in_dsh_words() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    *stored.list_error.lock().unwrap() = Some(PersistenceError::Other("disk gone".into()));
    let error = query(&store, &stored).list_sessions().await.unwrap_err();
    assert_eq!(
        error.message,
        "session persistence listing failed: disk gone"
    );
    assert_eq!(error.code, "SESSION_QUERY_PERSISTENCE_FAILED");
}

#[tokio::test]
async fn a_stored_log_is_read_cold_with_its_interrupted_turn_closed_in_memory() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    let entries = log(vec![SessionEvent::turn_start(0), user("hello")]);
    let closers = interrupted_turn_closers(&entries);
    assert!(!closers.is_empty(), "the fixture leaves its turn open");
    stored.put(header("cold", 5), entries.clone());

    let snapshot = query(&store, &stored)
        .read_session(&id("cold"))
        .await
        .unwrap();
    assert_eq!(snapshot.session, header("cold", 5));
    assert_eq!(snapshot.inherited_event_count, 0);
    let mut expected = entries;
    expected.extend(closers);
    assert_eq!(snapshot.events, expected);
    // Nothing was made live, and storage holds what it held.
    assert!(store.get(&id("cold")).is_none());
    assert_eq!(stored.sessions.lock().unwrap()[&id("cold")].1.len(), 2);
}

#[tokio::test]
async fn a_live_session_is_read_without_asking_storage() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    // Storage would fail, but a live session never reaches it.
    *stored.list_error.lock().unwrap() = Some(PersistenceError::Other("disk gone".into()));
    let session = store.create_with(header("chat", 1)).unwrap();
    session.append(user("hi")).unwrap();
    let snapshot = query(&store, &stored)
        .read_session(&id("chat"))
        .await
        .unwrap();
    assert_eq!(snapshot.events, session.events());
}

#[tokio::test]
async fn an_unlisted_or_missing_session_is_not_found() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    for query in [
        query(&store, &stored),
        SessionQuery::new(Arc::clone(&store), None),
    ] {
        let error = query.read_surface(&id("missing")).await.unwrap_err();
        assert_eq!(error.message, "session \"missing\" not found");
        assert_eq!(error.code, "SESSION_QUERY_SESSION_NOT_FOUND");
    }
}

#[tokio::test]
async fn read_failures_say_corrupt_or_failed() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    stored.put(header("cold", 5), log(vec![user("hello")]));

    *stored.read_error.lock().unwrap() = Some(PersistenceError::Corruption("bad frame".into()));
    let error = query(&store, &stored)
        .list_events(&id("cold"))
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "stored session \"cold\" is corrupt: bad frame"
    );
    assert_eq!(error.code, "SESSION_QUERY_CORRUPT_SESSION");

    *stored.read_error.lock().unwrap() = Some(PersistenceError::Other("io".into()));
    let error = query(&store, &stored)
        .list_events(&id("cold"))
        .await
        .unwrap_err();
    assert_eq!(error.message, "failed to read stored session \"cold\": io");
    assert_eq!(error.code, "SESSION_QUERY_PERSISTENCE_FAILED");
}

#[tokio::test]
async fn a_stored_header_that_differs_from_the_listing_conflicts() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    stored.put(header("cold", 5), log(vec![user("hello")]));
    stored
        .listed_as
        .lock()
        .unwrap()
        .insert(id("cold"), header("cold", 6));
    let error = query(&store, &stored)
        .read_session(&id("cold"))
        .await
        .unwrap_err();
    assert_eq!(error.code, "SESSION_QUERY_SOURCE_CONFLICT");
}

#[tokio::test]
async fn events_are_current_shadowed_or_log_only_and_the_surface_is_what_the_model_sees() {
    let store = Arc::new(SessionStore::new());
    let session = store.create_with(header("chat", 1)).unwrap();
    session
        .append_all([
            SessionEvent::turn_start(0),
            user("first"),
            user("second"),
            replacing(1, "first, again"),
        ])
        .unwrap();
    let query = SessionQuery::new(Arc::clone(&store), None);

    let records = query.list_events(&id("chat")).await.unwrap();
    let seen: Vec<_> = records
        .iter()
        .map(|record| (record.seq.0, record.event_type.as_str(), record.surface))
        .collect();
    assert_eq!(
        seen,
        [
            (0, "turn/start", EventSurface::LogOnly),
            (1, "user/message", EventSurface::Shadowed),
            (2, "user/message", EventSurface::Current),
            (3, "user/message", EventSurface::Current),
        ]
    );
    assert!(records.iter().all(|record| record.session_id == id("chat")));
    assert_eq!(EventSurface::LogOnly.as_str(), "log-only");

    let surface = query.read_surface(&id("chat")).await.unwrap();
    assert_eq!(surface.captured_through_seq, Some(Seq(3)));
    let events = session.events();
    assert_eq!(surface.events, [events[3].clone(), events[2].clone()]);

    let empty = store.create_with(header("empty", 2)).unwrap();
    assert!(empty.is_empty());
    let surface = query.read_surface(&id("empty")).await.unwrap();
    assert_eq!(surface.captured_through_seq, None);
    assert!(surface.events.is_empty());
}

#[tokio::test]
async fn search_is_refused_under_open_at_never() {
    let query = SessionQuery::new(Arc::new(SessionStore::new()), None);
    assert_eq!(query.config(), &SessionQueryConfig::default());
    let error = query.assert_search_enabled().unwrap_err();
    assert_eq!(
        error.message,
        "session search is disabled: this deployment configures the session-query index with openAt \"never\""
    );
    assert_eq!(error.code, "SESSION_QUERY_SEARCH_DISABLED");
}
