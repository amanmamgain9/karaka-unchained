//! Titles folded from `session/title` events, one at a time and in a
//! batch, as dsh's `session-query` reads them (`readTitle`,
//! `readTitleSnapshots`, `corpus.ts`'s `projectMany`; `foldSessionTitle`).

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::{Stored, header, id, log, query, user};
use karaka_session::{Passthrough, Seq, SessionEvent, SessionStore};
use karaka_session_persistence::PersistenceError;
use karaka_session_query::{SessionQuery, SessionTitleModel, SessionTitleSource, fold_title};
use serde_json::{Value, json};

fn title(data: Value) -> SessionEvent {
    SessionEvent::Passthrough(Passthrough {
        event_type: "session/title".into(),
        data,
        surface_op: None,
        source_event_seqs: None,
    })
}

#[tokio::test]
async fn the_last_title_event_wins_with_its_seq_and_time() {
    let store = Arc::new(SessionStore::new());
    let session = store.create_with(header("chat", 1)).unwrap();
    session
        .append_all([
            user("plan a trip"),
            title(json!({ "title": "Trip", "messageSeqs": [0], "source": { "kind": "fallback" } })),
            title(json!({ "title": "Trip to Kyoto", "messageSeqs": [0],
                          "source": { "kind": "provider", "provider": "titles",
                                      "model": { "provider": "deepseek", "model": "deepseek-chat" } } })),
        ])
        .unwrap();
    store.create_with(header("untitled", 2)).unwrap();
    let query = SessionQuery::new(Arc::clone(&store), None);

    let snapshot = query.read_title(&id("chat")).await.unwrap().unwrap();
    assert_eq!(snapshot.title, "Trip to Kyoto");
    assert_eq!(snapshot.message_seqs, [Seq(0)]);
    assert_eq!(
        snapshot.source,
        SessionTitleSource::Provider {
            provider: "titles".into(),
            model: Some(SessionTitleModel {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
            }),
        }
    );
    assert_eq!(snapshot.event_seq, Seq(2));
    assert_eq!(snapshot.updated_at, session.events()[2].time);

    let observed = query.read_title_snapshot(&id("untitled")).await.unwrap();
    assert_eq!(observed.session, header("untitled", 2));
    assert_eq!(observed.title, None);
    let error = query.read_title(&id("missing")).await.unwrap_err();
    assert_eq!(error.code, "SESSION_QUERY_SESSION_NOT_FOUND");
}

#[test]
fn a_malformed_title_is_refused() {
    let entries = log(vec![title(
        json!({ "title": "x", "messageSeqs": [], "source": { "kind": "robot" } }),
    )]);
    let error = fold_title(&entries).unwrap_err();
    assert_eq!(
        error.message,
        "stored session title at seq 0 is malformed: source kind is not fallback, provider or user"
    );
    assert_eq!(error.code, "SESSION_QUERY_CORRUPT_SESSION");
    let renamed = log(vec![title(
        json!({ "title": "Mine", "messageSeqs": [], "source": { "kind": "user" } }),
    )]);
    assert_eq!(
        fold_title(&renamed).unwrap().unwrap().source,
        SessionTitleSource::User
    );
}

#[tokio::test]
async fn a_batch_keeps_first_seen_order_lists_once_and_isolates_failures() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    store.create_with(header("live", 1)).unwrap();
    for name in ["cold-a", "cold-b"] {
        stored.put(
            header(name, 2),
            log(vec![title(json!({ "title": name, "messageSeqs": [],
                                    "source": { "kind": "user" } }))]),
        );
    }
    stored.put(
        header("broken", 3),
        log(vec![title(
            json!({ "title": 7, "messageSeqs": [], "source": { "kind": "user" } }),
        )]),
    );
    let query = query(&store, &stored);
    let ids = [
        id("cold-b"),
        id("live"),
        id("missing"),
        id("cold-b"),
        id("broken"),
        id("cold-a"),
    ];

    let results = query.read_title_snapshots(&ids).await;
    let seen: Vec<_> = results
        .iter()
        .map(|(id, result)| {
            let outcome = match result {
                Ok(observed) => observed
                    .title
                    .as_ref()
                    .map_or("untitled".to_owned(), |title| title.title.clone()),
                Err(error) => error.code.to_owned(),
            };
            (id.to_string(), outcome)
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("cold-b".into(), "cold-b".into()),
            ("live".into(), "untitled".into()),
            ("missing".into(), "SESSION_QUERY_SESSION_NOT_FOUND".into()),
            ("broken".into(), "SESSION_QUERY_CORRUPT_SESSION".into()),
            ("cold-a".into(), "cold-a".into()),
        ]
    );
    // One listing for the batch, and one read per stored session.
    assert_eq!(stored.lists.load(Ordering::Relaxed), 1);
    assert_eq!(stored.opens.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn a_failed_listing_fails_only_the_sessions_that_needed_it() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    store.create_with(header("live", 1)).unwrap();
    stored.put(header("cold", 2), Vec::new());
    *stored.list_error.lock().unwrap() = Some(PersistenceError::Other("disk gone".into()));
    let results = query(&store, &stored)
        .read_title_snapshots(&[id("live"), id("cold")])
        .await;
    assert!(results[0].1.is_ok());
    let error = results[1].1.as_ref().unwrap_err();
    assert_eq!(
        error.message,
        "session persistence listing failed: disk gone"
    );
}
