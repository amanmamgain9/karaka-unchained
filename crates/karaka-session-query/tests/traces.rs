//! Traces and `readEvent`, as dsh's `session-query` gives them
//! (`tracing.ts`, `index.ts:360-407`).

mod common;

use std::sync::Arc;

use common::{Stored, header, id, query, replacing, user};
use karaka_session::{Seq, SessionEvent, SessionHeader, SessionId, SessionStore};
use karaka_session_query::{
    EventSurface, Lineage, SessionEventReadRequest, SessionQuery, SessionQueryConfig,
};

fn child(name: &str, created_at: u64, parent: &str) -> SessionHeader {
    let mut header = header(name, created_at);
    header.parent_session = Some(SessionId::new(parent));
    header
}

/// A live session: a turn start, two prompts, then the first replaced
/// twice over.
fn replaced(store: &SessionStore) {
    let session = store.create_with(header("chat", 1)).unwrap();
    session
        .append_all([
            SessionEvent::turn_start(0),
            user("first"),
            user("second"),
            replacing(1, "first, again"),
            replacing(3, "first, a third time"),
        ])
        .unwrap();
}

#[tokio::test]
async fn an_event_trace_follows_its_replacements_and_citations() {
    let store = Arc::new(SessionStore::new());
    replaced(&store);
    let query = SessionQuery::new(Arc::clone(&store), None);

    let first = query.trace_event(&id("chat"), Seq(1)).await.unwrap();
    assert_eq!(first.session, header("chat", 1));
    assert_eq!(first.target.surface, EventSurface::Shadowed);
    assert_eq!(first.replaced_by, Some(Seq(3)));
    assert_eq!(first.replacement_chain, [Seq(3), Seq(4)]);
    assert!(first.replaced_event_seqs.is_empty());
    assert!(first.source_event_seqs.is_empty());
    assert_eq!(first.derived_event_seqs, [Seq(3)]);

    let middle = query.trace_event(&id("chat"), Seq(3)).await.unwrap();
    assert_eq!(middle.replaced_by, Some(Seq(4)));
    assert_eq!(middle.replacement_chain, [Seq(4)]);
    assert_eq!(middle.replaced_event_seqs, [Seq(1)]);
    assert_eq!(middle.source_event_seqs, [Seq(1)]);
    assert_eq!(middle.derived_event_seqs, [Seq(4)]);

    let last = query.trace_event(&id("chat"), Seq(4)).await.unwrap();
    assert_eq!(last.target.surface, EventSurface::Current);
    assert_eq!(last.replaced_by, None);
    assert!(last.replacement_chain.is_empty());

    let error = query.trace_event(&id("chat"), Seq(9)).await.unwrap_err();
    assert_eq!(error.message, "session \"chat\" has no event at seq 9");
    assert_eq!(error.code, "SESSION_QUERY_EVENT_NOT_FOUND");
}

#[tokio::test]
async fn a_session_trace_gives_ancestors_and_ordered_descendants() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    store.create_with(header("root", 1)).unwrap();
    stored.put(child("late", 30, "root"), Vec::new());
    store.create_with(child("early", 20, "root")).unwrap();
    store.create_with(child("grandchild", 40, "early")).unwrap();
    let query = query(&store, &stored);

    let trace = query.trace_session(&id("grandchild")).await.unwrap();
    let names = |records: &[karaka_session_query::SessionRecord]| -> Vec<String> {
        records
            .iter()
            .map(|record| record.header.id.to_string())
            .collect()
    };
    assert_eq!(names(&trace.ancestors), ["early", "root"]);
    assert!(trace.descendants.is_empty());
    let Lineage::Complete { root } = &trace.lineage else {
        panic!("the chain is known");
    };
    assert_eq!(root.header.id, id("root"));

    let trace = query.trace_session(&id("root")).await.unwrap();
    assert!(trace.ancestors.is_empty());
    assert_eq!(
        trace.lineage,
        Lineage::Complete {
            root: trace.target.clone()
        }
    );
    let children: Vec<_> = trace
        .descendants
        .iter()
        .map(|node| {
            (
                node.session.header.id.to_string(),
                node.session.live,
                node.descendants.len(),
            )
        })
        .collect();
    assert_eq!(
        children,
        [("early".into(), true, 1), ("late".into(), false, 0)]
    );
    assert_eq!(
        trace.descendants[0].descendants[0].session.header.id,
        id("grandchild")
    );
}

#[tokio::test]
async fn a_lineage_that_leaves_the_corpus_is_partial_and_a_loop_is_refused() {
    let store = Arc::new(SessionStore::new());
    store.create_with(child("orphan", 1, "gone")).unwrap();
    store.create_with(child("a", 2, "b")).unwrap();
    store.create_with(child("b", 3, "a")).unwrap();
    let query = SessionQuery::new(Arc::clone(&store), None);

    let trace = query.trace_session(&id("orphan")).await.unwrap();
    assert_eq!(
        trace.lineage,
        Lineage::Partial {
            unresolved_parent_id: id("gone")
        }
    );
    let error = query.trace_session(&id("a")).await.unwrap_err();
    assert_eq!(error.message, "session lineage contains a cycle at \"a\"");
    assert_eq!(error.code, "SESSION_QUERY_INVALID_LINEAGE");
    let error = query.trace_session(&id("missing")).await.unwrap_err();
    assert_eq!(error.code, "SESSION_QUERY_SESSION_NOT_FOUND");
}

#[tokio::test]
async fn reading_an_event_gives_a_window_clamped_to_the_log() {
    let store = Arc::new(SessionStore::new());
    replaced(&store);
    let events = store.get(&id("chat")).unwrap().events();
    let query = SessionQuery::new(Arc::clone(&store), None);
    let request = |seq, before, after| SessionEventReadRequest {
        session_id: id("chat"),
        seq: Seq(seq),
        before,
        after,
    };

    let window = query
        .read_event(&request(1, Some(5), Some(1)))
        .await
        .unwrap();
    assert_eq!(window.target, events[1]);
    assert_eq!((window.start_seq, window.end_seq), (Seq(0), Seq(2)));
    assert_eq!(window.events, events[0..=2]);
    assert_eq!(window.session, header("chat", 1));

    let alone = query.read_event(&request(4, None, Some(3))).await.unwrap();
    assert_eq!((alone.start_seq, alone.end_seq), (Seq(4), Seq(4)));
    assert_eq!(alone.events, [events[4].clone()]);

    let error = query.read_event(&request(5, None, None)).await.unwrap_err();
    assert_eq!(error.message, "session \"chat\" has no event at seq 5");
}

#[tokio::test]
async fn a_window_wider_than_the_config_allows_is_refused_before_reading() {
    let query = SessionQuery::with_config(
        Arc::new(SessionStore::new()),
        None,
        SessionQueryConfig {
            read_window_max: 2,
            ..SessionQueryConfig::default()
        },
    );
    let request = SessionEventReadRequest {
        session_id: id("missing"),
        seq: Seq(0),
        before: Some(2),
        after: Some(3),
    };
    let error = query.read_event(&request).await.unwrap_err();
    assert_eq!(error.message, "after must be an integer between 0 and 2");
    assert_eq!(error.code, "SESSION_QUERY_INVALID_WINDOW");
}
