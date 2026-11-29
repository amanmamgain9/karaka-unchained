//! Filters over sessions and over events' text, and the text itself, as
//! dsh's `session-query` gives them (`filters.ts`, `documents.ts`,
//! `extraction.ts`).

mod common;

use std::sync::Arc;

use common::{Stored, header, id, query, replacing, user};
use karaka_session::{
    CancelCause, Extra, Failure, Passthrough, SessionEvent, SessionId, SessionStore, ToolCallData,
    TurnEndReason,
};
use karaka_session_persistence::PersistenceError;
use karaka_session_query::{
    Availability, EventFilter, EventSurface, Range, SessionFilter, SessionQuery,
    compile_text_filter, event_text,
};
use serde_json::json;

fn range(from: Option<f64>, to: Option<f64>) -> Range {
    Range { from, to }
}

#[tokio::test]
async fn session_filters_are_anded_and_their_values_ored() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    let mut in_project = header("project", 30);
    in_project.cwd = Some("/work".into());
    store.create_with(in_project).unwrap();
    let mut forked = header("forked", 20);
    forked.parent_session = Some(SessionId::new("project"));
    stored.put(forked, Vec::new());
    store.create_with(header("plain", 10)).unwrap();
    let query = query(&store, &stored);
    let names = |filters: Vec<SessionFilter>| {
        let query = &query;
        async move {
            query
                .filter_sessions(&filters)
                .await
                .unwrap()
                .into_iter()
                .map(|record| record.header.id.to_string())
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(names(vec![]).await, ["project", "forked", "plain"]);
    assert_eq!(
        names(vec![SessionFilter::Cwd(vec![None])]).await,
        ["forked", "plain"]
    );
    assert_eq!(
        names(vec![SessionFilter::Parent(vec![Some(id("project"))])]).await,
        ["forked"]
    );
    assert_eq!(
        names(vec![SessionFilter::Availability(vec![
            Availability::Persisted
        ])])
        .await,
        ["forked"]
    );
    assert_eq!(
        names(vec![
            SessionFilter::CreatedAt(range(Some(15.0), None)),
            SessionFilter::Id(vec![id("plain"), id("project")]),
        ])
        .await,
        ["project"]
    );
}

#[tokio::test]
async fn a_bad_range_is_refused_before_anything_is_read() {
    let store = Arc::new(SessionStore::new());
    let stored = Arc::new(Stored::default());
    *stored.list_error.lock().unwrap() = Some(PersistenceError::Other("disk gone".into()));
    let query = query(&store, &stored);
    for (filter, message) in [
        (
            range(Some(f64::NAN), None),
            "session created-at filter from must be finite",
        ),
        (
            range(None, Some(f64::INFINITY)),
            "session created-at filter to must be finite",
        ),
        (
            range(Some(2.0), Some(1.0)),
            "session created-at filter from must be less than or equal to to",
        ),
    ] {
        let error = query
            .filter_sessions(&[SessionFilter::CreatedAt(filter)])
            .await
            .unwrap_err();
        assert_eq!(error.message, message);
        assert_eq!(error.code, "SESSION_QUERY_INVALID_FILTER");
    }
    let error = query
        .filter_events(
            &id("missing"),
            &[EventFilter::Seq(range(Some(3.0), Some(1.0)))],
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "session seq filter from must be less than or equal to to"
    );
}

#[tokio::test]
async fn event_filters_match_text_literally_ignoring_case_and_spacing() {
    let store = Arc::new(SessionStore::new());
    let session = store.create_with(header("chat", 1)).unwrap();
    session
        .append_all([
            SessionEvent::turn_start(0),
            user("Hello   World (1+1)"),
            user("goodbye world"),
            replacing(1, "hello again"),
        ])
        .unwrap();
    let query = SessionQuery::new(Arc::clone(&store), None);
    let seqs = |filters: Vec<EventFilter>| {
        let query = &query;
        async move {
            query
                .filter_events(&id("chat"), &filters)
                .await
                .unwrap()
                .into_iter()
                .map(|document| document.record.seq.0)
                .collect::<Vec<_>>()
        }
    };

    // The turn start has no text, so no document.
    assert_eq!(seqs(vec![]).await, [1, 2, 3]);
    assert_eq!(
        seqs(vec![EventFilter::Text("hello world".into())]).await,
        [1]
    );
    // Literal: the regex characters are matched as themselves.
    assert_eq!(seqs(vec![EventFilter::Text("(1+1)".into())]).await, [1]);
    assert_eq!(seqs(vec![EventFilter::Text("WORLD".into())]).await, [1, 2]);
    assert_eq!(
        seqs(vec![
            EventFilter::Text("world".into()),
            EventFilter::Surface(vec![EventSurface::Current]),
        ])
        .await,
        [2]
    );
    assert_eq!(
        seqs(vec![
            EventFilter::Type(vec!["user/message".into()]),
            EventFilter::Seq(range(Some(2.0), Some(3.0))),
        ])
        .await,
        [2, 3]
    );

    let documents = query.filter_events(&id("chat"), &[]).await.unwrap();
    assert_eq!(documents[0].text, "Hello   World (1+1)");

    // Blank text is refused once the session is read.
    let error = query
        .filter_events(&id("chat"), &[EventFilter::Text(" \u{FEFF}\n".into())])
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "session text filter must contain non-whitespace text"
    );
    assert_eq!(error.code, "SESSION_QUERY_INVALID_FILTER");
    let error = query
        .filter_events(&id("missing"), &[EventFilter::Text(" ".into())])
        .await
        .unwrap_err();
    assert_eq!(error.code, "SESSION_QUERY_SESSION_NOT_FOUND");
}

#[test]
fn the_text_filter_treats_any_run_of_whitespace_alike() {
    let pattern = compile_text_filter("  tab \u{3000} line ").unwrap();
    assert!(pattern.is_match("a TAB\t\n line"));
    assert!(!pattern.is_match("tabline"));
}

#[test]
fn event_text_is_what_dsh_extracts() {
    let call = SessionEvent::ToolCall(ToolCallData {
        turn: 0,
        step: 0,
        call_id: "c".into(),
        name: "read_file".into(),
        arguments: " {\"path\":\"a\"} ".into(),
        extra: Extra::new(),
    });
    assert_eq!(event_text(&call), "read_file\n{\"path\":\"a\"}");
    let failed = SessionEvent::turn_end(
        0,
        TurnEndReason::Error(Failure {
            message: "rate limited".into(),
            code: "RATE_LIMIT".into(),
            status: None,
            provider_retry_after_ms: None,
            request_id: None,
            offload_images: None,
        }),
    );
    assert_eq!(event_text(&failed), "error\nrate limited");
    assert_eq!(
        event_text(&SessionEvent::turn_end(
            0,
            TurnEndReason::Aborted(CancelCause::User)
        )),
        "aborted"
    );
    assert_eq!(
        event_text(&SessionEvent::turn_end(0, TurnEndReason::Interrupted)),
        "interrupted"
    );
    assert_eq!(
        event_text(&SessionEvent::turn_end(0, TurnEndReason::Completed)),
        ""
    );
    assert_eq!(event_text(&SessionEvent::turn_start(0)), "");
    let todos = SessionEvent::Passthrough(Passthrough {
        event_type: "todo/write".into(),
        data: json!({ "todos": [
            { "status": "pending", "content": "write tests" },
            { "status": "done", "content": " " },
        ] }),
        surface_op: None,
        source_event_seqs: None,
    });
    assert_eq!(event_text(&todos), "pending\nwrite tests\ndone");
    let other = SessionEvent::Passthrough(Passthrough {
        event_type: "plan/mode".into(),
        data: json!({ "text": "not searchable" }),
        surface_op: None,
        source_event_seqs: None,
    });
    assert_eq!(event_text(&other), "");
}
