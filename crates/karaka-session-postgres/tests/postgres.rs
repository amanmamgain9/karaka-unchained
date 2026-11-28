//! The backend against a real Postgres: the refusals at start, what is
//! written and read back, the checks on stored seqs, the handover of the
//! store's lock, a lost connection, an escaped NUL, the live write path,
//! TLS, and the seam's contract.
//!
//! Every test but the first needs `KARAKA_TEST_POSTGRES_URL`, the admin
//! URL of a throwaway server (see `common/db.rs`); without it they say
//! they were skipped, and pass.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::db::{TestDb, TlsProxy, admin_url, server_address, with_address};
use common::*;
use karaka_session::{SessionEvent, SessionStore, UserMessage, UserSource};
use karaka_session_persistence::{
    CreateOptions, DurableSessions, LiveWriter, PersistenceError, SessionAccess, SessionPersistence,
};
use karaka_session_postgres::{ConnectOptions, PostgresSessionPersistence, Tls};

/// The test's database, or a skip.
macro_rules! database {
    ($name:literal) => {
        match admin_url($name) {
            Some(url) => TestDb::new(&url, $name).await,
            None => return,
        }
    };
}

fn refused(result: Result<PostgresSessionPersistence, PersistenceError>) -> String {
    match result {
        Ok(_) => panic!("expected the start to be refused"),
        Err(error) => error.to_string(),
    }
}

#[tokio::test]
async fn the_url_and_identifiers_are_refused_before_connecting() {
    let options = |url: &str, tls: Tls, schema: &str| ConnectOptions {
        url: url.into(),
        schema: schema.into(),
        prefix: "karaka".into(),
        role: "karaka_runtime".into(),
        tls,
    };
    let verified = || Tls::Verified { ca: None };
    for (options, message) in [
        (
            options("mysql://u:p@db.example.com/d", verified(), "public"),
            "Use a Postgres connection URL.",
        ),
        (
            options("postgres://u:p@db.example.com/d", Tls::Off, "public"),
            "Karaka requires verified TLS outside loopback.",
        ),
        (
            options(
                "postgres://u.ref:p@aws-0-eu-west-1.pooler.supabase.com:6543/postgres",
                verified(),
                "public",
            ),
            "Karaka requires a direct connection or the Supabase session pooler on port 5432.",
        ),
        (
            options("postgres://u:p@127.0.0.1:1/d", Tls::Off, "Public"),
            "Invalid Postgres storage identifier.",
        ),
    ] {
        let lines = Lines::default();
        assert_eq!(
            refused(PostgresSessionPersistence::connect(options, lines.log()).await),
            message
        );
    }
}

#[tokio::test]
async fn only_the_restricted_login_is_let_in() {
    let db = database!("role");
    let message = "Karaka requires its restricted database login, not application or administrator credentials.";
    // The administrator.
    let admin = ConnectOptions {
        url: db.admin_url.clone(),
        role: "postgres".into(),
        ..db.options()
    };
    assert_eq!(
        refused(PostgresSessionPersistence::connect(admin, Lines::default().log()).await),
        message
    );
    // Another login's name.
    let other = ConnectOptions {
        role: "karaka_runtime".into(),
        ..db.options()
    };
    assert_eq!(
        refused(PostgresSessionPersistence::connect(other, Lines::default().log()).await),
        message
    );
    // The login, given any power beyond its grants.
    for power in ["bypassrls", "createdb", "createrole"] {
        db.sql(&format!("alter role {} {power}", db.role)).await;
        assert_eq!(
            refused(
                PostgresSessionPersistence::connect(db.options(), Lines::default().log()).await
            ),
            message,
            "{power}"
        );
        db.sql(&format!("alter role {} no{power}", db.role)).await;
    }
    connect(db.options()).await.close().await.unwrap();
}

#[tokio::test]
async fn missing_tables_fail_the_start_and_nothing_is_installed() {
    let db = database!("probe");
    let options = ConnectOptions {
        prefix: "absent".into(),
        ..db.options()
    };
    let message =
        refused(PostgresSessionPersistence::connect(options, Lines::default().log()).await);
    assert_eq!(
        message,
        format!("relation \"{}.absent_sessions\" does not exist", db.schema)
    );
    let tables = db
        .texts(&format!(
            "select tablename::text from pg_tables where schemaname = '{}' order by 1",
            db.schema
        ))
        .await;
    assert_eq!(
        tables,
        [
            [Some("karaka_events".to_owned())],
            [Some("karaka_sessions".to_owned())]
        ]
    );
}

#[tokio::test]
async fn sessions_are_stored_as_nodes_runtime_stores_them_and_reopen() {
    let db = database!("store");
    let persistence = connect(db.options()).await;
    let header = meta("chat", Some("/work"));
    let handle = persistence
        .create(header.clone(), CreateOptions::default())
        .await
        .unwrap();
    // The header is stored at create, before any event.
    let rows = db
        .texts(&format!(
            "select header::text, next_seq::text, revision::text, inherited_event_count::text from {}",
            db.table("sessions")
        ))
        .await;
    assert_eq!(
        rows,
        [[
            Some(
                r#"{"version":4,"id":"chat","createdAt":1000,"cwd":"/work","isSeeded":false}"#
                    .to_owned()
            ),
            Some("0".into()),
            Some("0".into()),
            Some("0".into()),
        ]]
    );
    let empty = persistence.stat(&id("chat")).await.unwrap().unwrap();
    assert_eq!(empty.header, header);

    handle.append(one_turn_log()).await.unwrap();
    assert_eq!(handle.read(0, None).await.unwrap(), one_turn_log());
    assert_eq!(handle.read(3, None).await.unwrap(), one_turn_log()[3..]);
    assert_eq!(handle.read(1, Some(3)).await.unwrap(), one_turn_log()[1..4]);
    assert!(handle.read(6, None).await.unwrap().is_empty());
    assert!(handle.read(100, None).await.unwrap().is_empty());
    // Each row is the event's JSON, in Node's key order.
    let events = db
        .texts(&format!(
            "select seq::text, event::text from {} order by seq",
            db.table("events")
        ))
        .await;
    assert_eq!(events.len(), 6);
    assert_eq!(
        events[1][1].as_deref(),
        Some(
            r#"{"type":"user/message","seq":1,"time":2,"data":{"id":"one-turn-user","role":"user","content":[{"type":"text","text":"hi"}],"source":{"kind":"user"}},"surfaceOp":"append"}"#
        )
    );
    let cursor = db
        .texts(&format!(
            "select next_seq::text, revision::text from {}",
            db.table("sessions")
        ))
        .await;
    assert_eq!(cursor, [[Some("6".to_owned()), Some("1".to_owned())]]);

    // The revision is the source, the incarnation and the count of appends.
    let revision = persistence
        .stat(&id("chat"))
        .await
        .unwrap()
        .unwrap()
        .revision;
    let parts: Vec<&str> = revision.split(':').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].len(), 64);
    assert_ne!(revision, empty.revision);
    assert_eq!(parts[2], "1");
    assert_eq!(persistence.list().await.unwrap()[0].revision, revision);
    handle.close().await.unwrap();
    persistence.close().await.unwrap();

    // Another runtime opens it and carries on at the next seq.
    let persistence = connect(db.options()).await;
    let writer = persistence
        .open(&id("chat"), SessionAccess::Write)
        .await
        .unwrap();
    assert_eq!(writer.header(), &header);
    writer.append(second_turn(6)).await.unwrap();
    assert_eq!(
        seqs(&writer.read(0, None).await.unwrap()),
        [0, 1, 2, 3, 4, 5, 6, 7]
    );
    writer.close().await.unwrap();
    persistence.close().await.unwrap();
    // A closed store refuses.
    let refusal = persistence.stat(&id("chat")).await.unwrap_err();
    assert_eq!(refusal.to_string(), "Karaka session storage is closed.");
}

#[tokio::test]
async fn a_seeded_session_keeps_its_inherited_count_and_a_bad_count_is_refused() {
    let db = database!("seeded");
    let persistence = connect(db.options()).await;
    let refusal = persistence
        .create(
            meta("unseeded", None),
            CreateOptions {
                inherited_event_count: 2,
            },
        )
        .await
        .err()
        .unwrap();
    assert_eq!(refusal.to_string(), "Invalid inherited event count.");
    let mut header = meta("fork", None);
    header.is_seeded = true;
    header.parent_session = Some(id("chat"));
    let handle = persistence
        .create(
            header.clone(),
            CreateOptions {
                inherited_event_count: 6,
            },
        )
        .await
        .unwrap();
    handle.append(one_turn_log()).await.unwrap();
    handle.close().await.unwrap();
    let reader = persistence
        .open(&id("fork"), SessionAccess::Read)
        .await
        .unwrap();
    assert_eq!(reader.inherited_event_count(), 6);
    assert_eq!(reader.header(), &header);
    reader.close().await.unwrap();
    persistence.close().await.unwrap();
}

#[tokio::test]
async fn stored_seqs_that_do_not_run_on_are_refused() {
    let db = database!("gaps");
    let persistence = connect(db.options()).await;
    let handle = persistence
        .create(meta("gaps", None), CreateOptions::default())
        .await
        .unwrap();
    handle.append(one_turn_log()).await.unwrap();
    let events = db.table("events");
    let sessions = db.table("sessions");

    // A row past the cursor.
    db.sql(&format!(
        "insert into {events} values ('gaps', 6, '{{\"type\":\"turn/start\",\"seq\":6,\"time\":9,\"data\":{{\"turn\":2}}}}')"
    ))
    .await;
    let message = "Karaka's stored event sequence is not contiguous.";
    assert_eq!(handle.read(0, None).await.unwrap_err().to_string(), message);
    let refusal = persistence
        .open(&id("gaps"), SessionAccess::Read)
        .await
        .err()
        .unwrap();
    assert_eq!(refusal.to_string(), message);
    db.sql(&format!("delete from {events} where seq = 6")).await;

    // A row whose event says another seq.
    db.sql(&format!(
        "update {events} set event = '{{\"type\":\"step/start\",\"seq\":9,\"time\":3,\"data\":{{\"turn\":1,\"step\":1}}}}' where seq = 2"
    ))
    .await;
    assert_eq!(handle.read(0, None).await.unwrap_err().to_string(), message);
    db.sql(&format!(
        "update {events} set event = '{{\"type\":\"step/start\",\"seq\":2,\"time\":3,\"data\":{{\"turn\":1,\"step\":1}}}}' where seq = 2"
    ))
    .await;
    assert_eq!(handle.read(0, None).await.unwrap(), one_turn_log());

    // A gap before where a read starts.
    db.sql(&format!("delete from {events} where seq = 1")).await;
    db.sql(&format!("update {sessions} set next_seq = 6")).await;
    assert_eq!(
        handle.read(3, None).await.unwrap_err().to_string(),
        "Karaka's stored event prefix is not contiguous."
    );
    db.sql(&format!(
        "insert into {events} select 'gaps', 1, '{}'::json",
        serde_json::to_string(&one_turn_log()[1])
            .unwrap()
            .replace('\'', "''")
    ))
    .await;

    // A cursor moved on by someone else.
    db.sql(&format!("update {sessions} set next_seq = 7")).await;
    assert_eq!(
        handle.append(second_turn(6)).await.unwrap_err().to_string(),
        "Karaka append conflicts with the stored event sequence."
    );
    db.sql(&format!("update {sessions} set next_seq = 6")).await;
    // Seqs that don't continue the log.
    assert_eq!(
        handle.append(second_turn(7)).await.unwrap_err().to_string(),
        "Karaka append conflicts with the stored event sequence."
    );

    // A header changed under the writer.
    db.sql(&format!(
        "update {sessions} set header = '{{\"version\":4,\"id\":\"gaps\",\"createdAt\":1001,\"isSeeded\":false}}'"
    ))
    .await;
    assert_eq!(
        handle.append(second_turn(6)).await.unwrap_err().to_string(),
        "Karaka session metadata is missing or does not match."
    );
    // The same header, its keys in another order, still matches.
    db.sql(&format!(
        "update {sessions} set header = '{{\"isSeeded\":false,\"createdAt\":1000,\"id\":\"gaps\",\"version\":4}}'"
    ))
    .await;
    handle.append(second_turn(6)).await.unwrap();
    // Nothing a refusal touched was kept.
    assert_eq!(
        seqs(&handle.read(0, None).await.unwrap()),
        [0, 1, 2, 3, 4, 5, 6, 7]
    );
    handle.close().await.unwrap();
    persistence.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_runtime_waits_for_the_lock_then_takes_over() {
    let db = database!("handover");
    let first = connect(db.options()).await;
    let handle = first
        .create(meta("held", None), CreateOptions::default())
        .await
        .unwrap();
    handle.append(one_turn_log()).await.unwrap();

    // The second starts while the first runs...
    let lines = Lines::default();
    let second = Arc::new(
        PostgresSessionPersistence::connect(db.options(), lines.log())
            .await
            .expect("the second starts while the first owns the store"),
    );
    // ...but its storage work waits.
    let waiting = {
        let second = Arc::clone(&second);
        tokio::spawn(async move { second.stat(&id("held")).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!waiting.is_finished(), "the second ran before the handover");
    assert_eq!(
        lines.taken(),
        ["Another Karaka runtime owns the session store; waiting for it to stop."]
    );

    // The first stops, writing what it had, and the second takes over.
    handle.close().await.unwrap();
    first.close().await.unwrap();
    let snapshot = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the second took over")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.header, meta("held", None));
    assert_eq!(
        lines.taken(),
        [
            "Another Karaka runtime owns the session store; waiting for it to stop.",
            "Karaka took over the session store."
        ]
    );
    // The lock is a session lock on the store's table name, as Node takes it.
    let held = db
        .texts(&format!(
            "select count(*)::text from pg_locks l join pg_stat_activity a on a.pid = l.pid \
             where l.locktype = 'advisory' and a.usename = '{}' \
             and ((l.classid::bigint << 32) | l.objid::bigint) = hashtextextended('{}.karaka_sessions', 0)",
            db.role, db.schema
        ))
        .await;
    assert_eq!(held, [[Some("1".to_owned())]]);

    // A third, closed while it waits, gives up.
    let third = connect(db.options()).await;
    let held = id("held");
    let pending = third.stat(&held);
    let (stat, closed) = tokio::join!(pending, async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        third.close().await
    });
    assert_eq!(
        stat.unwrap_err().to_string(),
        "Karaka session storage closed before taking ownership."
    );
    closed.unwrap();
    second.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_connection_fails_every_later_operation() {
    let db = database!("lost");
    let persistence = connect(db.options()).await;
    assert!(persistence.stat(&id("x")).await.unwrap().is_none());
    db.disconnect_runtime().await;
    let message =
        "Karaka lost its database ownership connection; restart the runtime before continuing.";
    let mut last = String::new();
    for _ in 0..50 {
        last = persistence.stat(&id("x")).await.unwrap_err().to_string();
        if last == message {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(last, message);
    assert_eq!(persistence.list().await.unwrap_err().to_string(), message);
    persistence.close().await.unwrap();
}

#[tokio::test]
async fn an_escaped_zero_byte_survives_because_the_column_is_json() {
    let db = database!("nul");
    let persistence = connect(db.options()).await;
    let handle = persistence
        .create(meta("nul", None), CreateOptions::default())
        .await
        .unwrap();
    let mut log = vec![karaka_session::Entry {
        seq: karaka_session::Seq(0),
        time: karaka_session::Time(1),
        ignorable: false,
        event: SessionEvent::turn_start(1),
    }];
    log.push(karaka_session::Entry {
        seq: karaka_session::Seq(1),
        time: karaka_session::Time(2),
        ignorable: false,
        event: SessionEvent::user(UserMessage::text("u", UserSource::user(), "a\u{0}b")),
    });
    handle.append(log.clone()).await.unwrap();
    assert_eq!(handle.read(0, None).await.unwrap(), log);
    let stored = db
        .texts(&format!(
            "select event::text from {} where seq = 1",
            db.table("events")
        ))
        .await;
    assert!(stored[0][0].as_deref().unwrap().contains(r"a\u0000b"));
    // `jsonb` would have refused it.
    let refusal = db
        .admin
        .query(
            &format!(
                "select event::jsonb from {} where seq = 1",
                db.table("events")
            ),
            &[],
        )
        .await
        .unwrap_err();
    assert!(
        refusal
            .as_db_error()
            .unwrap()
            .message()
            .contains("unsupported Unicode escape sequence"),
        "{refusal:?}"
    );
    handle.close().await.unwrap();
    persistence.close().await.unwrap();
}

fn user(text: &str) -> SessionEvent {
    SessionEvent::user(UserMessage::text(
        format!("user-{text}"),
        UserSource::user(),
        text,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_events_are_written_at_once_and_flush_and_close_drain() {
    let db = database!("live");
    let persistence: Arc<dyn SessionPersistence> = Arc::new(connect(db.options()).await);
    let store = Arc::new(SessionStore::new());
    let durable = DurableSessions::new(Arc::clone(&store), Arc::clone(&persistence));
    let session = durable
        .open(id("live"), Some("/work".into()))
        .await
        .unwrap();
    session.append(SessionEvent::turn_start(1)).unwrap();
    session.append(user("hello")).unwrap();
    // No batching window: the next tick writes them.
    let count = || async {
        db.texts(&format!(
            "select count(*)::text from {}",
            db.table("events")
        ))
        .await[0][0]
            .clone()
            .unwrap()
    };
    let mut written = String::new();
    for _ in 0..40 {
        written = count().await;
        if written == "2" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(written, "2");

    // The store's flush is the barrier...
    session.append(user("again")).unwrap();
    assert!(store.flush(&id("live")).await.unwrap());
    assert_eq!(count().await, "3");
    // ...and closing drains what is left.
    for n in 0..50 {
        session.append(user(&format!("n{n}"))).unwrap();
    }
    durable.close().await.unwrap();
    assert_eq!(count().await, "53");
    let reader = persistence
        .open(&id("live"), SessionAccess::Read)
        .await
        .unwrap();
    assert_eq!(reader.read(0, None).await.unwrap(), session.events());
    reader.close().await.unwrap();

    // A writer of its own drains on close, too.
    let handle = persistence
        .create(meta("writer", None), CreateOptions::default())
        .await
        .unwrap();
    let writer = LiveWriter::new(handle);
    for entry in one_turn_log() {
        writer.enqueue(&entry);
    }
    writer.close().await.unwrap();
    let reader = persistence
        .open(&id("writer"), SessionAccess::Read)
        .await
        .unwrap();
    assert_eq!(reader.read(0, None).await.unwrap(), one_turn_log());
    reader.close().await.unwrap();
}

#[tokio::test]
async fn the_persistence_flush_and_close_wait_for_every_writer() {
    let db = database!("flushall");
    let persistence = connect(db.options()).await;
    let kept = persistence
        .create(meta("kept", None), CreateOptions::default())
        .await
        .unwrap();
    kept.append(one_turn_log()).await.unwrap();
    let closing = persistence
        .create(meta("closing", None), CreateOptions::default())
        .await
        .unwrap();
    closing.close().await.unwrap();
    persistence.flush().await.unwrap();
    // Unlike JSONL, a session closed unwritten stays stored, empty.
    assert!(persistence.stat(&id("closing")).await.unwrap().is_some());
    persistence.close().await.unwrap();
    // The handles outlive the store, and say so.
    assert_eq!(
        kept.append(second_turn(6)).await.unwrap_err().to_string(),
        "Karaka session storage is closed."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verified_tls_with_a_ca_from_the_config() {
    let Some(url) = admin_url("tls") else { return };
    let db = TestDb::new(&url, "tls").await;
    let Some(proxy) = TlsProxy::start(server_address(&url)).await else {
        eprintln!("skipped verified_tls_with_a_ca_from_the_config: no openssl to make its keys");
        return;
    };
    let through = |host: &str| with_address(&db.url(), proxy.address).replace("127.0.0.1", host);
    // The CA, as an environment variable holds it, each newline written out.
    let config = karaka_session_postgres::PostgresConfig {
        schema: db.schema.clone(),
        role: db.role.clone(),
        ..Default::default()
    };
    let ca = proxy.ca.replace('\n', "\\n");
    for host in ["127.0.0.1", "localhost"] {
        let options = config
            .connect_options(|name| match name {
                "KARAKA_DATABASE_URL" => Some(through(host)),
                "KARAKA_DATABASE_SSL_CA" => Some(ca.clone()),
                _ => None,
            })
            .unwrap();
        let persistence = connect(options).await;
        let handle = persistence
            .create(meta(host, None), CreateOptions::default())
            .await
            .unwrap();
        handle.close().await.unwrap();
        persistence.close().await.unwrap();
    }
    // Without the CA, the system's roots don't know the server.
    let options = config
        .connect_options(|name| (name == "KARAKA_DATABASE_URL").then(|| through("127.0.0.1")))
        .unwrap();
    let message =
        refused(PostgresSessionPersistence::connect(options, Lines::default().log()).await);
    assert!(message.contains("UnknownIssuer"), "{message}");
    // A server without TLS is refused when TLS is asked for.
    let options = ConnectOptions {
        tls: Tls::Verified {
            ca: Some(proxy.ca.clone()),
        },
        ..db.options()
    };
    let message =
        refused(PostgresSessionPersistence::connect(options, Lines::default().log()).await);
    assert!(message.contains("server does not support TLS"), "{message}");
}

/// The seam's contract cases that hold for this backend. (dsh:
/// `runPersistenceContract`, as the JSONL backend's `contract.rs` runs
/// it.) Left out, because the plugin differs on purpose: a created
/// session is stored at once, so it is visible to other instances and
/// isn't erased when closed unwritten; there is no torn tail to cut; and
/// an append of an event type this build doesn't know is refused at once,
/// as the plugin validates every batch before writing it.
mod contract {
    use super::*;

    #[tokio::test]
    async fn round_trips_through_one_write_handle() {
        let db = database!("c_round");
        let persistence = connect(db.options()).await;
        let header = meta("round-trip", Some("/work"));
        let handle = persistence
            .create(header.clone(), CreateOptions::default())
            .await
            .unwrap();
        assert_eq!(handle.access(), SessionAccess::Write);
        assert_eq!(handle.header(), &header);
        handle.append(one_turn_log()).await.unwrap();
        handle.append(Vec::new()).await.unwrap();
        assert_eq!(handle.read(0, Some(2)).await.unwrap(), one_turn_log()[..2]);
        handle.flush().await.unwrap();
        handle.close().await.unwrap();
        persistence.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn duplicates_are_refused_pending_racing_and_stored() {
        let db = database!("c_dup");
        let persistence = connect(db.options()).await;
        let first = persistence
            .create(meta("dup", None), CreateOptions::default())
            .await
            .unwrap();
        let refusal = persistence
            .create(meta("dup", None), CreateOptions::default())
            .await
            .err()
            .unwrap();
        assert_eq!(refusal.to_string(), "session \"dup\" already exists");
        first.close().await.unwrap();
        // Stored, so refused after the creator closes too: the insert's
        // unique violation.
        assert!(matches!(
            persistence
                .create(meta("dup", None), CreateOptions::default())
                .await
                .err()
                .unwrap(),
            PersistenceError::AlreadyExists(_)
        ));
        let (a, b) = tokio::join!(
            persistence.create(meta("race", None), CreateOptions::default()),
            persistence.create(meta("race", None), CreateOptions::default()),
        );
        let (winner, loser) = match (a, b) {
            (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
            _ => panic!("exactly one create wins"),
        };
        assert!(matches!(loser, PersistenceError::AlreadyExists(_)));
        winner.close().await.unwrap();
        persistence.close().await.unwrap();
    }

    #[tokio::test]
    async fn absent_sessions_are_not_found() {
        let db = database!("c_absent");
        let persistence = connect(db.options()).await;
        for access in [SessionAccess::Read, SessionAccess::Write] {
            let refusal = persistence.open(&id("absent"), access).await.err().unwrap();
            assert_eq!(refusal.to_string(), "session \"absent\" not found");
        }
        assert!(persistence.stat(&id("absent")).await.unwrap().is_none());
        // The failed write open gave its claim up.
        persistence
            .create(meta("absent", None), CreateOptions::default())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        persistence.close().await.unwrap();
    }

    #[tokio::test]
    async fn one_write_handle_at_a_time_and_a_dropped_one_lets_go() {
        let db = database!("c_owned");
        let persistence = connect(db.options()).await;
        let creator = persistence
            .create(meta("owned", None), CreateOptions::default())
            .await
            .unwrap();
        let refusal = persistence
            .open(&id("owned"), SessionAccess::Write)
            .await
            .err()
            .unwrap();
        assert_eq!(
            refusal.to_string(),
            "session \"owned\" is already owned by an active write handle"
        );
        creator.append(one_turn_log()).await.unwrap();
        creator.close().await.unwrap();
        {
            let writer = persistence
                .open(&id("owned"), SessionAccess::Write)
                .await
                .unwrap();
            writer.append(second_turn(6)).await.unwrap();
        }
        let reopened = persistence
            .open(&id("owned"), SessionAccess::Write)
            .await
            .unwrap();
        assert_eq!(
            seqs(&reopened.read(0, None).await.unwrap()),
            [0, 1, 2, 3, 4, 5, 6, 7]
        );
        reopened.close().await.unwrap();
        persistence.close().await.unwrap();
    }

    #[tokio::test]
    async fn read_and_closed_handles_refuse() {
        let db = database!("c_refuse");
        let persistence = connect(db.options()).await;
        let writer = persistence
            .create(meta("ro", None), CreateOptions::default())
            .await
            .unwrap();
        writer.append(one_turn_log()).await.unwrap();
        let reader = persistence
            .open(&id("ro"), SessionAccess::Read)
            .await
            .unwrap();
        assert_eq!(
            reader.append(second_turn(6)).await.unwrap_err().to_string(),
            "session \"ro\": append is not available on a read handle"
        );
        assert!(matches!(
            reader.flush().await.unwrap_err(),
            PersistenceError::ReadOnly { .. }
        ));
        // A reader sees the writer's later appends.
        writer.append(second_turn(6)).await.unwrap();
        assert_eq!(seqs(&reader.read(0, None).await.unwrap()).len(), 8);
        reader.close().await.unwrap();
        writer.close().await.unwrap();
        writer.close().await.unwrap();
        assert_eq!(
            writer.read(0, None).await.unwrap_err().to_string(),
            "session \"ro\": read on a closed handle"
        );
        assert!(matches!(
            writer.flush().await.unwrap_err(),
            PersistenceError::HandleClosed { .. }
        ));
        persistence.close().await.unwrap();
    }

    #[tokio::test]
    async fn an_unknown_event_type_is_refused_on_append_and_on_open() {
        let db = database!("c_vocab");
        let persistence = connect(db.options()).await;
        let handle = persistence
            .create(meta("vocab", None), CreateOptions::default())
            .await
            .unwrap();
        handle.append(one_turn_log()).await.unwrap();
        let mystery = entries(serde_json::json!([
            { "type": "mystery/event", "seq": 6, "time": 7, "data": { "payload": true } }
        ]));
        assert!(matches!(
            handle.append(mystery).await.unwrap_err(),
            PersistenceError::FormatUnsupported { .. }
        ));
        handle.close().await.unwrap();
        // Written by another runtime, it is refused on open.
        db.sql(&format!(
            "insert into {} values ('vocab', 6, '{{\"type\":\"mystery/event\",\"seq\":6,\"time\":7,\"data\":{{}}}}'); \
             update {} set next_seq = 7",
            db.table("events"),
            db.table("sessions")
        ))
        .await;
        for access in [
            SessionAccess::Write,
            SessionAccess::Write,
            SessionAccess::Read,
        ] {
            let refusal = persistence.open(&id("vocab"), access).await.err().unwrap();
            assert!(
                refusal
                    .to_string()
                    .contains("\"mystery/event\" (seq 6) unknown"),
                "{refusal}"
            );
        }
        persistence.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_newer_format_is_refused_on_open() {
        let db = database!("c_version");
        db.sql(&format!(
            "insert into {} (id, header) values ('later', '{{\"version\":5,\"id\":\"later\",\"createdAt\":1,\"isSeeded\":false}}')",
            db.table("sessions")
        ))
        .await;
        let persistence = connect(db.options()).await;
        let refusal = persistence
            .open(&id("later"), SessionAccess::Read)
            .await
            .err()
            .unwrap();
        assert!(matches!(
            refusal,
            PersistenceError::FormatUnsupported { .. }
        ));
        assert!(
            refusal.to_string().contains("upgrade the harness"),
            "{refusal}"
        );
        persistence.close().await.unwrap();
    }
}
