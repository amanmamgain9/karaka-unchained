//! The physical store: one connection, the advisory lock that makes this
//! runtime the store's one owner, and every operation run in turn as one
//! repeatable-read transaction on that connection. (Play This Life:
//! `karaka/plugins/session-postgres/store.mjs`, `PostgresSessionStore`.)
//!
//! Session validation isn't here; it is the persistence's, through the
//! seam's checks, as the plugin keeps it in `index.mjs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use karaka_session_persistence::{MAX_SAFE_INTEGER, PersistenceError};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Config, Connection, NoTls, Socket};

use crate::address::{self, Address};
use crate::json::{JsonText, RawJson};
use crate::tls::{MakeRustls, client_config};
use crate::{ConnectOptions, Log, Tls};

/// How long a waiting runtime sleeps between tries for the lock.
const POLL: Duration = Duration::from_millis(250);

/// The most rows one insert writes. (store.mjs: its loop of 1000.)
const BATCH: usize = 1000;

/// What a lost connection leaves every later operation with.
const LOST: &str =
    "Karaka lost its database ownership connection; restart the runtime before continuing.";

/// Whether this runtime owns the store yet.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ownership {
    Waiting,
    Owned,
    /// Taking it failed, with this message.
    Failed(String),
}

/// The session tables' names, quoted for SQL, and the text the lock is
/// named by.
struct Tables {
    sessions: String,
    events: String,
    /// `schema.prefix_sessions`, unquoted, as the plugin passes it to
    /// `hashtextextended`, so a Node runtime and this one take one lock.
    lock: String,
}

/// What changes as the store connects, fails and closes.
#[derive(Default)]
struct State {
    client: Option<Arc<Client>>,
    closed: bool,
    failure: Option<String>,
    connection: Option<JoinHandle<()>>,
    owner: Option<JoinHandle<()>>,
}

/// A stored session, as one read finds it.
pub(crate) struct Stored {
    /// The header, as stored.
    pub meta: Value,
    pub inherited_event_count: u64,
    /// The events from the seq asked for, as stored.
    pub events: Vec<Value>,
}

/// A stored session's header and revision, without its events.
pub(crate) struct Snapshot {
    pub meta: Value,
    pub revision: String,
}

/// One row to append: its seq and its text.
pub(crate) struct Row {
    pub seq: u64,
    pub text: String,
}

pub(crate) struct Store {
    tables: Tables,
    role: String,
    source: String,
    /// Every operation waits its turn here, so they run one at a time, in
    /// the order they were asked for.
    queue: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<State>,
    /// Set by `close`: a runtime still waiting for the lock stops.
    closing: AtomicBool,
    ownership: watch::Sender<Ownership>,
    log: Log,
}

impl Store {
    /// Checks the URL and identifiers, connects, checks the login and the
    /// tables, and starts waiting for the lock. It returns before the lock
    /// is held: a runtime still running owns the store until it stops, and
    /// every operation waits for the handover. (store.mjs: the constructor,
    /// then `open`.)
    pub async fn connect(options: ConnectOptions, log: Log) -> Result<Arc<Self>, PersistenceError> {
        let ConnectOptions {
            url,
            schema,
            prefix,
            role,
            tls,
        } = options;
        let address = Address::parse(&url).map_err(PersistenceError::Other)?;
        address::check(&address, tls != Tls::Off, [&schema, &prefix, &role])
            .map_err(PersistenceError::Other)?;
        let source = address::source(&address, &schema, &prefix);
        let mut config: Config = url
            .parse()
            .map_err(|error: tokio_postgres::Error| PersistenceError::Other(describe(&error)))?;
        config
            .application_name("karaka-session-postgres")
            .connect_timeout(Duration::from_secs(15))
            .ssl_mode(match tls {
                Tls::Off => tokio_postgres::config::SslMode::Disable,
                Tls::Verified { .. } => tokio_postgres::config::SslMode::Require,
            });
        let store = Arc::new(Self {
            tables: Tables {
                sessions: format!("\"{schema}\".\"{prefix}_sessions\""),
                events: format!("\"{schema}\".\"{prefix}_events\""),
                lock: format!("{schema}.{prefix}_sessions"),
            },
            role,
            source,
            queue: Arc::new(tokio::sync::Mutex::new(())),
            state: Mutex::new(State::default()),
            closing: AtomicBool::new(false),
            ownership: watch::Sender::new(Ownership::Waiting),
            log,
        });
        let connected = match tls {
            Tls::Off => store.open(&config, NoTls).await,
            Tls::Verified { ca } => {
                let rustls = client_config(ca.as_deref()).map_err(PersistenceError::Other)?;
                store.open(&config, MakeRustls::new(rustls)).await
            }
        };
        if let Err(error) = connected {
            store.fail(error.clone());
            return Err(PersistenceError::Other(error));
        }
        let owner = tokio::spawn(Arc::clone(&store).own());
        store.lock().owner = Some(owner);
        Ok(store)
    }

    /// Connects, then checks the login and the tables. (store.mjs:
    /// `connect`.)
    async fn open<T>(self: &Arc<Self>, config: &Config, tls: T) -> Result<(), String>
    where
        T: MakeTlsConnect<Socket> + Send,
        T::TlsConnect: Send,
        T::Stream: Send + 'static,
        <T::TlsConnect as tokio_postgres::tls::TlsConnect<Socket>>::Future: Send,
    {
        let (client, connection) = config
            .connect(tls)
            .await
            .map_err(|error| describe(&error))?;
        self.watch(connection);
        let client = Arc::new(client);
        self.lock().client = Some(Arc::clone(&client));
        // postgres.js sends these with the startup message; the session
        // pooler is sure to take them as settings.
        client
            .batch_execute("set statement_timeout = 30000; set lock_timeout = 10000")
            .await
            .map_err(|error| describe(&error))?;
        let identity = client
            .query_typed(
                "select rolname, rolsuper, rolbypassrls, rolcreatedb, rolcreaterole \
                 from pg_roles where rolname = current_user",
                &[],
            )
            .await
            .map_err(|error| describe(&error))?;
        let restricted = identity.first().is_some_and(|row| {
            row.get::<_, String>(0) == self.role
                && !row.get::<_, bool>(1)
                && !row.get::<_, bool>(2)
                && !row.get::<_, bool>(3)
                && !row.get::<_, bool>(4)
        });
        if !restricted {
            return Err(
                "Karaka requires its restricted database login, not application or \
                        administrator credentials."
                    .into(),
            );
        }
        // Installing the tables is the reviewed migrations' job, never the
        // runtime's: this only finds them.
        for probe in [
            format!(
                "select id, header, incarnation, next_seq, revision, inherited_event_count \
                 from {} limit 0",
                self.tables.sessions
            ),
            format!(
                "select session_id, seq, event from {} limit 0",
                self.tables.events
            ),
        ] {
            client
                .query_typed(&probe, &[])
                .await
                .map_err(|error| describe(&error))?;
        }
        Ok(())
    }

    /// Runs the connection, and when it ends while the store is open, every
    /// later operation fails: the lock went with it. (store.mjs:
    /// `onclose`.)
    fn watch<S, T>(self: &Arc<Self>, connection: Connection<S, T>)
    where
        Connection<S, T>:
            std::future::Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
    {
        let store: Weak<Self> = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let _ = connection.await;
            if let Some(store) = store.upgrade() {
                let mut state = store.lock();
                if !state.closed {
                    state.failure = Some(LOST.into());
                }
            }
        });
        self.lock().connection = Some(task);
    }

    /// Tries for the lock every [`POLL`] until it is held, saying once that
    /// it waits and, after waiting, that it took over. (store.mjs: `own`.)
    async fn own(self: Arc<Self>) {
        let mut waiting = false;
        let outcome = loop {
            if self.closing.load(Ordering::SeqCst) {
                break Err("Karaka session storage closed before taking ownership.".to_owned());
            }
            let Some(client) = self.lock().client.clone() else {
                break Err("Karaka session storage closed before taking ownership.".to_owned());
            };
            let tried = client
                .query_typed(
                    "select pg_try_advisory_lock(hashtextextended($1, 0)) as acquired",
                    &[(&self.tables.lock, Type::TEXT)],
                )
                .await;
            drop(client);
            match tried {
                Err(error) => break Err(describe(&error)),
                Ok(rows) if rows.first().is_some_and(|row| row.get::<_, bool>(0)) => {
                    if waiting {
                        (self.log)("Karaka took over the session store.");
                    }
                    break Ok(());
                }
                Ok(_) => {}
            }
            if !waiting {
                (self.log)(
                    "Another Karaka runtime owns the session store; waiting for it to stop.",
                );
            }
            waiting = true;
            tokio::time::sleep(POLL).await;
        };
        match outcome {
            Ok(()) => self.ownership.send_replace(Ownership::Owned),
            Err(error) => {
                self.fail(error.clone());
                self.ownership.send_replace(Ownership::Failed(error))
            }
        };
    }

    /// Fails the store for good, and lets the connection go. (store.mjs:
    /// `fail`.)
    fn fail(&self, error: String) {
        let mut state = self.lock();
        state.failure = Some(error);
        state.closed = true;
        state.client = None;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `operation` in its turn, inside one repeatable-read transaction,
    /// once the store is owned: committed when it succeeds, rolled back
    /// when it fails. (store.mjs: `run`.)
    ///
    /// Once its turn has come, the transaction runs to its end even if the
    /// caller stops waiting, so the connection is never left inside one.
    pub async fn run<T, F, Fut>(self: &Arc<Self>, operation: F) -> Result<T, PersistenceError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Client>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, PersistenceError>> + Send,
    {
        let turn = Arc::clone(&self.queue).lock_owned().await;
        let store = Arc::clone(self);
        tokio::spawn(async move {
            let _turn = turn;
            store.transaction(operation).await
        })
        .await
        .map_err(|error| {
            PersistenceError::Other(format!("Karaka session storage failed: {error}"))
        })?
    }

    async fn transaction<T, F, Fut>(&self, operation: F) -> Result<T, PersistenceError>
    where
        F: FnOnce(Arc<Client>) -> Fut,
        Fut: std::future::Future<Output = Result<T, PersistenceError>>,
    {
        if self.lock().closed {
            return Err(PersistenceError::Other(
                "Karaka session storage is closed.".into(),
            ));
        }
        let ownership = self
            .ownership
            .subscribe()
            .wait_for(|ownership| *ownership != Ownership::Waiting)
            .await
            .map(|ownership| ownership.clone())
            .unwrap_or(Ownership::Failed(
                "Karaka session storage is closed.".into(),
            ));
        if let Ownership::Failed(error) = ownership {
            return Err(PersistenceError::Other(error));
        }
        let client = {
            let state = self.lock();
            if let Some(failure) = &state.failure {
                return Err(PersistenceError::Other(failure.clone()));
            }
            match &state.client {
                Some(client) => Arc::clone(client),
                None => {
                    return Err(PersistenceError::Other(
                        "Karaka session storage is closed.".into(),
                    ));
                }
            }
        };
        client
            .batch_execute("begin isolation level repeatable read")
            .await
            .map_err(db)?;
        let outcome = match operation(Arc::clone(&client)).await {
            Ok(value) => client
                .batch_execute("commit")
                .await
                .map(|()| value)
                .map_err(db),
            Err(error) => Err(error),
        };
        if outcome.is_err() {
            // A lost connection takes its lock and its transaction with it.
            let _ = client.batch_execute("rollback").await;
        }
        outcome
    }

    /// Waits for every operation asked for before the call. (index.mjs's
    /// `flush`: `await this.store.queue`.)
    pub async fn settled(&self) {
        drop(self.queue.lock().await);
    }

    /// A revision: the source, the row's incarnation and its count of
    /// appends. (store.mjs: `revision`.)
    fn revision(&self, incarnation: &str, revision: i64) -> String {
        format!("{}:{incarnation}:{revision}", self.source)
    }

    /// The stored session `id` with its events from `from_seq` on, every
    /// seq checked to be where it should be; `None` when it isn't stored.
    /// (store.mjs: `read`.)
    pub async fn read(
        self: &Arc<Self>,
        id: &str,
        from_seq: u64,
    ) -> Result<Option<Stored>, PersistenceError> {
        let store = Arc::clone(self);
        let id = id.to_owned();
        self.run(move |client| async move {
            let sessions = &store.tables.sessions;
            let events = &store.tables.events;
            let rows = client
                .query_typed(
                    &format!(
                        "select header, next_seq, inherited_event_count \
                         from {sessions} where id = $1"
                    ),
                    &[(&id, Type::TEXT)],
                )
                .await
                .map_err(db)?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let header: RawJson = row.get(0);
            let next: i64 = row.get(1);
            let inherited: i64 = row.get(2);
            let not_contiguous = || {
                PersistenceError::Other("Karaka's stored event sequence is not contiguous.".into())
            };
            let from = i64::try_from(from_seq)
                .ok()
                .filter(|from| *from as u64 <= MAX_SAFE_INTEGER)
                .ok_or_else(not_contiguous)?;
            let records = client
                .query_typed(
                    &format!(
                        "select seq, event from {events} \
                         where session_id = $1 and seq >= $2 order by seq"
                    ),
                    &[(&id, Type::TEXT), (&from, Type::INT8)],
                )
                .await
                .map_err(db)?;
            if !(0..=MAX_SAFE_INTEGER as i64).contains(&next)
                || records.len() as i64 != (next - from).max(0)
            {
                return Err(not_contiguous());
            }
            let mut stored = Vec::with_capacity(records.len());
            for (index, record) in records.iter().enumerate() {
                let expected = from + index as i64;
                let event = parse(&id, &record.get::<_, RawJson>(1).0)?;
                if record.get::<_, i64>(0) != expected
                    || event.get("seq").and_then(Value::as_i64) != Some(expected)
                {
                    return Err(not_contiguous());
                }
                stored.push(event);
            }
            if from > 0 {
                let prefix = client
                    .query_typed(
                        &format!(
                            "select count(*) as count, min(seq) as first, max(seq) as last \
                             from {events} where session_id = $1 and seq < $2"
                        ),
                        &[(&id, Type::TEXT), (&from, Type::INT8)],
                    )
                    .await
                    .map_err(db)?;
                let prefix = &prefix[0];
                let length = from.min(next);
                let count: i64 = prefix.get(0);
                let first: Option<i64> = prefix.get(1);
                let last: Option<i64> = prefix.get(2);
                if count != length || (length > 0 && (first != Some(0) || last != Some(length - 1)))
                {
                    return Err(PersistenceError::Other(
                        "Karaka's stored event prefix is not contiguous.".into(),
                    ));
                }
            }
            let meta = parse(&id, &header.0)?;
            if meta.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                return Err(PersistenceError::Other(
                    "Karaka's stored session identity does not match.".into(),
                ));
            }
            Ok(Some(Stored {
                meta,
                inherited_event_count: inherited as u64,
                events: stored,
            }))
        })
        .await
    }

    /// Stores a new session's header. A session already stored with the
    /// id is [`PersistenceError::AlreadyExists`]. (store.mjs:
    /// `materializeHeader`, with index.mjs's mapping of 23505.)
    pub async fn materialize_header(
        self: &Arc<Self>,
        id: &str,
        meta: String,
        inherited_event_count: u64,
    ) -> Result<(), PersistenceError> {
        let store = Arc::clone(self);
        let id = id.to_owned();
        self.run(move |client| async move {
            let inherited = inherited_event_count as i64;
            client
                .query_typed(
                    &format!(
                        "insert into {} (id, header, inherited_event_count) values ($1, $2, $3)",
                        store.tables.sessions
                    ),
                    &[
                        (&id, Type::TEXT),
                        (&JsonText(&meta), Type::JSON),
                        (&inherited, Type::INT8),
                    ],
                )
                .await
                .map_err(|error| {
                    if error.code() == Some(&SqlState::UNIQUE_VIOLATION) {
                        PersistenceError::AlreadyExists(karaka_session::SessionId::new(id.as_str()))
                    } else {
                        db(error)
                    }
                })?;
            Ok(())
        })
        .await
    }

    /// Appends `rows` to the session whose stored header is `meta`, with
    /// the cursor moved in the same transaction: the whole batch commits,
    /// or none of it. (store.mjs: `appendBatch`.)
    pub async fn append_batch(
        self: &Arc<Self>,
        id: &str,
        meta: Value,
        rows: Vec<Row>,
    ) -> Result<(), PersistenceError> {
        if rows.is_empty() {
            return Ok(());
        }
        let store = Arc::clone(self);
        let id = id.to_owned();
        self.run(move |client| async move {
            let sessions = &store.tables.sessions;
            let found = client
                .query_typed(
                    &format!("select header, next_seq from {sessions} where id = $1 for update"),
                    &[(&id, Type::TEXT)],
                )
                .await
                .map_err(db)?;
            // Equal as values, keys in any order, as `isDeepStrictEqual`.
            let matches = match found.first() {
                Some(row) => parse(&id, &row.get::<_, RawJson>(0).0)? == meta,
                None => false,
            };
            if !matches {
                return Err(PersistenceError::Other(
                    "Karaka session metadata is missing or does not match.".into(),
                ));
            }
            let next: i64 = found[0].get(1);
            let next = next as u64;
            if next + rows.len() as u64 > MAX_SAFE_INTEGER
                || rows
                    .iter()
                    .enumerate()
                    .any(|(index, row)| row.seq != next + index as u64)
            {
                return Err(PersistenceError::Other(
                    "Karaka append conflicts with the stored event sequence.".into(),
                ));
            }
            for chunk in rows.chunks(BATCH) {
                let seqs: Vec<i64> = chunk.iter().map(|row| row.seq as i64).collect();
                let texts: Vec<JsonText<'_>> =
                    chunk.iter().map(|row| JsonText(&row.text)).collect();
                let mut values = Vec::with_capacity(chunk.len());
                let mut params: Vec<(&(dyn ToSql + Sync), Type)> =
                    Vec::with_capacity(chunk.len() * 3);
                for (index, (seq, text)) in seqs.iter().zip(&texts).enumerate() {
                    let n = index * 3;
                    values.push(format!("(${}, ${}, ${})", n + 1, n + 2, n + 3));
                    params.push((&id, Type::TEXT));
                    params.push((seq, Type::INT8));
                    params.push((text, Type::JSON));
                }
                client
                    .query_typed(
                        &format!(
                            "insert into {} (session_id, seq, event) values {}",
                            store.tables.events,
                            values.join(", ")
                        ),
                        &params,
                    )
                    .await
                    .map_err(db)?;
            }
            let after = (next + rows.len() as u64) as i64;
            client
                .query_typed(
                    &format!(
                        "update {sessions} set next_seq = $1, revision = revision + 1 where id = $2"
                    ),
                    &[(&after, Type::INT8), (&id, Type::TEXT)],
                )
                .await
                .map_err(db)?;
            Ok(())
        })
        .await
    }

    /// A transaction that does nothing: a barrier that every operation
    /// before it has committed. (index.mjs: `store.run(() => {})`.)
    pub async fn barrier(self: &Arc<Self>) -> Result<(), PersistenceError> {
        self.run(|_| async { Ok(()) }).await
    }

    /// The session `id`'s header and revision; `None` when it isn't
    /// stored. (store.mjs: `stat`.)
    pub async fn stat(self: &Arc<Self>, id: &str) -> Result<Option<Snapshot>, PersistenceError> {
        let store = Arc::clone(self);
        let id = id.to_owned();
        self.run(move |client| async move {
            let rows = client
                .query_typed(
                    &format!(
                        "select header, incarnation::text, revision from {} where id = $1",
                        store.tables.sessions
                    ),
                    &[(&id, Type::TEXT)],
                )
                .await
                .map_err(db)?;
            rows.first().map(|row| store.snapshot(&id, row)).transpose()
        })
        .await
    }

    /// Every stored session's header and revision, by id. (store.mjs:
    /// `listSnapshots`.)
    pub async fn list(self: &Arc<Self>) -> Result<Vec<Snapshot>, PersistenceError> {
        let store = Arc::clone(self);
        self.run(move |client| async move {
            let rows = client
                .query_typed(
                    &format!(
                        "select header, incarnation::text, revision, id from {} order by id",
                        store.tables.sessions
                    ),
                    &[],
                )
                .await
                .map_err(db)?;
            rows.iter()
                .map(|row| store.snapshot(&row.get::<_, String>(3), row))
                .collect()
        })
        .await
    }

    fn snapshot(&self, id: &str, row: &tokio_postgres::Row) -> Result<Snapshot, PersistenceError> {
        Ok(Snapshot {
            meta: parse(id, &row.get::<_, RawJson>(0).0)?,
            revision: self.revision(&row.get::<_, String>(1), row.get(2)),
        })
    }

    /// Tells a runtime still waiting for the lock to stop waiting.
    pub fn begin_closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    /// Stops waiting for the lock, waits for the operations asked for, and
    /// closes the connection, which lets the lock go. (store.mjs: `close`.)
    pub async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let _turn = self.queue.lock().await;
        let (client, connection, owner) = {
            let mut state = self.lock();
            if state.closed {
                (None, state.connection.take(), state.owner.take())
            } else {
                state.closed = true;
                (
                    state.client.take(),
                    state.connection.take(),
                    state.owner.take(),
                )
            }
        };
        if let Some(owner) = owner {
            let _ = owner.await;
        }
        drop(client);
        // Dropping the client ends the connection. (store.mjs: `end` with
        // a 5 second timeout.)
        if let Some(mut connection) = connection
            && tokio::time::timeout(Duration::from_secs(5), &mut connection)
                .await
                .is_err()
        {
            connection.abort();
        }
    }
}

/// A stored `json` value read back; text that isn't JSON is damage.
fn parse(id: &str, text: &str) -> Result<Value, PersistenceError> {
    serde_json::from_str(text).map_err(|error| {
        PersistenceError::Corruption(format!(
            "stored session \"{id}\" failed validation: {error}"
        ))
    })
}

/// A database error as a persistence error.
fn db(error: tokio_postgres::Error) -> PersistenceError {
    PersistenceError::Other(describe(&error))
}

/// What went wrong: the server's message for a database error, as
/// postgres.js gives it, or the client's error with its causes.
pub(crate) fn describe(error: &tokio_postgres::Error) -> String {
    if let Some(db) = error.as_db_error() {
        return db.message().to_owned();
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
