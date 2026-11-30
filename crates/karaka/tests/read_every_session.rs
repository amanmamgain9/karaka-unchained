//! Reads every session in a Postgres session store the way `karaka serve`
//! reads one when a chat is opened or its history is asked for. It reports
//! what doesn't read, and what reads differently from the row Node's plugin
//! wrote. This is the cutover check for Play This Life's stored chats.
//!
//! ```text
//! KARAKA_DATABASE_URL=postgres://karaka_runtime:…@host:port/db \
//! KARAKA_DATABASE_SSL_CA_FILE=/path/to/ca.crt \
//!   cargo test -p karaka --test read_every_session -- --ignored --nocapture
//! ```
//!
//! It is ignored by default, since it needs a database. The URL is the
//! runtime's own, the `karaka_runtime` login that `karaka provision-postgres`
//! makes. The CA comes from `KARAKA_DATABASE_SSL_CA` or the file above, as
//! for `serve`. The tables are serve's defaults, `public.karaka_sessions` and
//! `public.karaka_events`. The test fails when a session doesn't read.
//!
//! # What it runs, for each stored session
//!
//! These are the reads serve's open and history paths make:
//!
//! 1. `stat`: the header, as browser authorization and ownership restore read
//!    it (`ApplicationChats::authorize_browser` and `header_of`,
//!    `KarakaIdentity::restore`).
//! 2. `open` and `read(0, None)`: the whole log, checked event by event and as
//!    a surface. This is `SessionQuery::observe_session`, behind the history
//!    route and the chat stream, and the read `DurableSessions::resume` makes.
//! 3. The suffix resume would append: the closers of a turn left open, then
//!    `session/end-seed`. They are counted, never written.
//! 4. The log plus that suffix, restored into a fresh in-memory store, as
//!    resume restores it. The store has the projections serve registers: the
//!    agent preset, inbox, approvals, questions, token meter, todos and
//!    working directory. From it the harness builds the model's history
//!    (`Session::history`, what the agent loop sends), the model selection
//!    (`application_state`) and every projection's view.
//! 5. The history route's wire events (`project`) for every event read.
//!
//! A second, read-only connection then reads each row's raw text, to name
//! the event behind a failure and to compare what Rust reads with what was
//! stored.
//!
//! # Read only
//!
//! Nothing is created, opened for writing or appended: resume's suffix is
//! counted but not written. The store's connection takes the store's advisory
//! lock, as any runtime does, so a `serve` started meanwhile waits for it to
//! finish. The raw connection sets `default_transaction_read_only`.
//!
//! # What it prints
//!
//! It prints ids, counts, event types, seqs, field paths and error kinds,
//! never an event's content. Every quoted string in an error message is
//! masked, and so is a field name that doesn't look like one. Panics are
//! caught and counted, and their messages are never printed.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use karaka_agent_loop::InboxProjection;
use karaka_agent_presets::AgentPresetProjection;
use karaka_model::Role;
use karaka_session::{
    Entry, LogError, Passthrough, Seq, SessionEvent, SessionHeader, SessionId, SessionLog,
    SessionStore, Time, TurnEndReason, interrupted_turn_closers, is_known_event_type,
};
use karaka_session_persistence::{PersistenceError, SessionAccess, SessionPersistence};
use karaka_session_postgres::{PostgresConfig, PostgresSessionPersistence, connection};
use karaka_session_projection::SessionProjections;
use karaka_token_meter::{
    ContextBreakdownProjection, ContextPressureProjection, TokenUsageProjection,
};
use karaka_tool_todo::TodosProjection;
use karaka_transport_http::{application_state, project};
use karaka_user_approval::ApprovalStateProjection;
use karaka_user_questions::UserQuestionsProjection;
use karaka_working_directory::WorkingDirectoryProjection;
use serde_json::Value;

/// What resume appends after a stored log, unless the log ends with one.
const END_SEED: &str = "session/end-seed";

/// The header keys dsh v4 writes.
const HEADER_KEYS: [&str; 9] = [
    "version",
    "id",
    "createdAt",
    "cwd",
    "parentSession",
    "isSeeded",
    "origin",
    "delegationDepth",
    "agentPreset",
];

/// Types the report counts on their own, as the cutover asked.
const WATCHED: [&str; 6] = [
    "session/end-seed",
    "approval/asked",
    "approval/decided",
    "llm/retry",
    "llm/retry-started",
    "assistant/attempt",
];

/// The longest the store may wait for another runtime's lock.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// One thing that didn't read.
struct Failure {
    session: String,
    stage: &'static str,
    seq: Option<u64>,
    event_type: Option<String>,
    kind: String,
    message: String,
}

/// A main-agent root chat whose last turn completed: one to continue.
struct Candidate {
    session: String,
    created_at: u64,
    events: usize,
    last_time: i64,
    turns: usize,
}

#[derive(Default)]
struct Report {
    stored_sessions: usize,
    listed: Option<usize>,
    listed_error: Option<String>,
    stat_ok: usize,
    read_ok: usize,
    restored_ok: usize,
    events_read: usize,
    raw_events: usize,
    raw_rows_parsed: usize,
    history_messages: BTreeMap<&'static str, usize>,
    history_with_system: usize,
    wire_events: usize,
    projection_views: BTreeMap<String, usize>,
    inbox_invalid: Vec<(String, u64)>,
    selections: BTreeMap<&'static str, usize>,
    failures: Vec<Failure>,
    by_type: BTreeMap<String, usize>,
    passthrough_types: BTreeMap<String, usize>,
    unknown_types: BTreeMap<(String, bool), usize>,
    watched_sessions: BTreeMap<&'static str, BTreeSet<String>>,
    lone_surrogates: Vec<(String, u64, String, Vec<String>)>,
    round_trip: BTreeMap<(String, String, String), (usize, String, u64)>,
    header_keys: BTreeMap<String, usize>,
    delegation_depth: BTreeMap<String, usize>,
    seeded: Vec<String>,
    inherited_nonzero: usize,
    presets: BTreeMap<String, usize>,
    children: usize,
    resume_closers: Vec<(String, usize)>,
    resume_end_seed: usize,
    ends_with_end_seed: usize,
    last_turn: BTreeMap<String, usize>,
    candidates: Vec<Candidate>,
    panics: Vec<(String, &'static str)>,
}

impl Report {
    fn fail(
        &mut self,
        session: &str,
        stage: &'static str,
        seq: Option<u64>,
        event_type: Option<&str>,
        kind: impl Into<String>,
        message: &str,
    ) {
        self.failures.push(Failure {
            session: session.to_owned(),
            stage,
            seq,
            event_type: event_type.map(str::to_owned),
            kind: kind.into(),
            message: mask(message),
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "reads a real session store: set KARAKA_DATABASE_URL (and the CA) to run it"]
async fn every_stored_session_reads_as_serve_reads_it() {
    let config = PostgresConfig {
        ca_file: std::env::var_os("KARAKA_DATABASE_SSL_CA_FILE").map(PathBuf::from),
        ..PostgresConfig::default()
    };
    let options = config
        .connect_options(|name| std::env::var(name).ok())
        .expect("KARAKA_DATABASE_URL, and the CA if the server needs one");

    // The raw connection, read only, for the rows' text.
    let (raw, mut messages) =
        connection::connect(&options.url, &options.tls, "karaka-read-every-session")
            .await
            .expect("the raw connection");
    tokio::spawn(async move { while messages.next().await.is_some() {} });
    raw.batch_execute("set default_transaction_read_only = on; set statement_timeout = 120000")
        .await
        .expect("a read-only session");

    let persistence = PostgresSessionPersistence::connect(
        options,
        Arc::new(|line: &str| println!("store: {line}")),
    )
    .await
    .expect("the store's connection");

    let mut report = Report::default();
    let listed = tokio::time::timeout(LOCK_WAIT, persistence.list())
        .await
        .expect("another runtime holds the store's lock; stop it first");
    match listed {
        Ok(snapshots) => report.listed = Some(snapshots.len()),
        Err(error) => report.listed_error = Some(mask(&error.to_string())),
    }

    let rows = raw
        .query(
            "select id, header::text, next_seq, inherited_event_count \
             from public.karaka_sessions order by id",
            &[],
        )
        .await
        .expect("the stored sessions");
    report.stored_sessions = rows.len();

    // Panics are counted, and their messages, which could quote content,
    // never printed.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    for row in &rows {
        let id: String = row.get(0);
        let header_text: String = row.get(1);
        let next_seq: i64 = row.get(2);
        let inherited: i64 = row.get(3);
        let events = raw
            .query(
                "select seq, event::text from public.karaka_events \
                 where session_id = $1 order by seq",
                &[&id],
            )
            .await
            .expect("a session's rows");
        let events: Vec<(i64, String)> = events
            .iter()
            .map(|event| (event.get(0), event.get(1)))
            .collect();
        if usize::try_from(next_seq).ok() != Some(events.len()) {
            report.fail(
                &id,
                "raw",
                None,
                None,
                "next_seq is not the row count",
                &format!("next_seq {next_seq}, {} rows", events.len()),
            );
        }
        if inherited != 0 {
            report.inherited_nonzero += 1;
        }
        diagnose_header(&mut report, &id, &header_text);
        diagnose_rows(&mut report, &id, &events);
        serve_read(&mut report, &persistence, &id).await;
    }
    std::panic::set_hook(hook);
    report
        .candidates
        .sort_by_key(|candidate| -candidate.last_time);

    persistence.close().await.expect("the store closes");
    print_report(&report);
    assert!(
        report.failures.is_empty() && report.panics.is_empty() && report.listed_error.is_none(),
        "{} failures, {} panics",
        report.failures.len(),
        report.panics.len()
    );
}

/// Steps 1 to 5: what serve reads, and builds from it.
async fn serve_read(report: &mut Report, persistence: &PostgresSessionPersistence, id: &str) {
    let session_id = SessionId::new(id);
    match persistence.stat(&session_id).await {
        Ok(Some(_)) => report.stat_ok += 1,
        Ok(None) => report.fail(id, "stat", None, None, "not found", ""),
        Err(error) => {
            report.fail(
                id,
                "stat",
                None,
                None,
                error_kind(&error),
                &error.to_string(),
            );
        }
    }
    let handle = match persistence.open(&session_id, SessionAccess::Read).await {
        Ok(handle) => handle,
        Err(error) => {
            let (seq, event_type) = located(&error.to_string());
            report.fail(
                id,
                "open",
                seq,
                event_type.as_deref(),
                error_kind(&error),
                &error.to_string(),
            );
            return;
        }
    };
    let header = handle.header().clone();
    let inherited = handle.inherited_event_count();
    let read = handle.read(0, None).await;
    let _ = handle.close().await;
    let entries = match read {
        Ok(entries) => entries,
        Err(error) => {
            let (seq, event_type) = located(&error.to_string());
            report.fail(
                id,
                "read",
                seq,
                event_type.as_deref(),
                error_kind(&error),
                &error.to_string(),
            );
            return;
        }
    };
    report.read_ok += 1;
    report.events_read += entries.len();
    for entry in &entries {
        if let SessionEvent::Passthrough(passthrough) = &entry.event {
            *report
                .passthrough_types
                .entry(passthrough.event_type.clone())
                .or_default() += 1;
        }
    }

    // The history route.
    match catch_unwind(AssertUnwindSafe(|| {
        entries
            .iter()
            .map(|entry| project(entry).len())
            .sum::<usize>()
    })) {
        Ok(count) => report.wire_events += count,
        Err(_) => report.panics.push((id.to_owned(), "project")),
    }

    // What resume would append, then restore.
    let closers = interrupted_turn_closers(&entries);
    let open_turn = !closers.is_empty();
    if open_turn {
        report.resume_closers.push((id.to_owned(), closers.len()));
    }
    let mut suffix = closers;
    let last = suffix.last().or(entries.last());
    if last.is_none_or(|entry| entry.event.event_type() != END_SEED) {
        suffix.push(Entry {
            seq: Seq((entries.len() + suffix.len()) as u64),
            time: Time::now(),
            ignorable: false,
            event: SessionEvent::Passthrough(Passthrough {
                event_type: END_SEED.into(),
                data: serde_json::json!({}),
                surface_op: None,
                source_event_seqs: None,
            }),
        });
        report.resume_end_seed += 1;
    } else {
        report.ends_with_end_seed += 1;
    }
    let mut log = entries.clone();
    log.extend(suffix);
    let restored = catch_unwind(AssertUnwindSafe(|| restore(&header, inherited, log)));
    match restored {
        Err(_) => report.panics.push((id.to_owned(), "restore")),
        Ok(Err(message)) => {
            let seq = located(&message).0;
            report.fail(id, "restore", seq, None, kind_of(&message), &message);
        }
        Ok(Ok(built)) => {
            report.restored_ok += 1;
            for (role, count) in built.roles {
                *report.history_messages.entry(role).or_default() += count;
            }
            if built.system {
                report.history_with_system += 1;
            }
            for key in built.views {
                *report.projection_views.entry(key).or_default() += 1;
            }
            if let Some(seq) = built.inbox_invalid {
                report.inbox_invalid.push((id.to_owned(), seq));
            }
            *report.selections.entry(built.selection).or_default() += 1;
        }
    }

    // The last turn's end, and whether this is a chat to continue.
    let turns: Vec<&TurnEndReason> = entries
        .iter()
        .filter_map(|entry| match &entry.event {
            SessionEvent::TurnEnd(end) => Some(&end.reason),
            _ => None,
        })
        .collect();
    let last_reason = turns.last().map_or("no turn", |reason| reason_name(reason));
    *report.last_turn.entry(last_reason.to_owned()).or_default() += 1;
    if header.agent_preset.as_deref() == Some("main-agent")
        && header.parent_session.is_none()
        && !header.is_seeded
        && last_reason == "completed"
        && !open_turn
    {
        report.candidates.push(Candidate {
            session: id.to_owned(),
            created_at: header.created_at,
            events: entries.len(),
            last_time: entries.last().map_or(0, |entry| entry.time.0),
            turns: turns.len(),
        });
    }
}

/// What step 4 built from a session.
struct Built {
    roles: BTreeMap<&'static str, usize>,
    system: bool,
    views: Vec<String>,
    inbox_invalid: Option<u64>,
    selection: &'static str,
}

/// Restores `log` into a fresh store with serve's projections, and builds
/// what the agent loop and the routes build from it.
fn restore(header: &SessionHeader, inherited: u64, log: Vec<Entry>) -> Result<Built, String> {
    let store = SessionStore::new();
    let projections = SessionProjections::new(&store);
    let register = |result: Result<_, _>| {
        result.map_err(|error: karaka_session_projection::ProjectionError| error.to_string())
    };
    let _registrations = [
        register(projections.register(AgentPresetProjection))?,
        register(projections.register(InboxProjection))?,
        register(projections.register_host_only(ApprovalStateProjection))?,
        register(projections.register(UserQuestionsProjection))?,
        register(projections.register(TokenUsageProjection))?,
        register(projections.register(ContextPressureProjection))?,
        register(projections.register(ContextBreakdownProjection))?,
        register(projections.register(TodosProjection))?,
        register(projections.register(WorkingDirectoryProjection))?,
    ];
    let session = store
        .restore_with(header.clone(), inherited, log)
        .map_err(|error| error.to_string())?;
    let history = session.history();
    let mut roles = BTreeMap::new();
    for message in &history.messages {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
            Role::Developer => "developer",
        };
        *roles.entry(role).or_default() += 1;
    }
    let state = application_state(&session.events());
    let selection = match (&state.pending, &state.last_used) {
        (Some(_), _) => "pending selection",
        (None, Some(_)) => "last used selection",
        (None, None) => "default selection",
    };
    let snapshot = projections.snapshot(&session, None);
    let inbox = projections.state_of::<InboxProjection>(&session);
    Ok(Built {
        roles,
        system: history.system.is_some(),
        views: snapshot.values.keys().cloned().collect(),
        inbox_invalid: inbox.and_then(|state| state.invalid.as_ref().map(|invalid| invalid.seq.0)),
        selection,
    })
}

/// The header's keys, and what Rust reads from them.
fn diagnose_header(report: &mut Report, id: &str, text: &str) {
    let header: Value = match serde_json::from_str(text) {
        Ok(header) => header,
        Err(error) => {
            report.fail(
                id,
                "raw header",
                None,
                None,
                kind_of(&error.to_string()),
                &error.to_string(),
            );
            return;
        }
    };
    let Some(record) = header.as_object() else {
        report.fail(id, "raw header", None, None, "not an object", "");
        return;
    };
    for key in record.keys() {
        let name = if HEADER_KEYS.contains(&key.as_str()) || key == "eventCount" {
            key.clone()
        } else {
            format!("unknown: {}", field(key))
        };
        *report.header_keys.entry(name).or_default() += 1;
    }
    if let Some(depth) = record.get("delegationDepth") {
        *report
            .delegation_depth
            .entry(depth.to_string())
            .or_default() += 1;
    }
    if record.get("isSeeded") == Some(&Value::Bool(true)) {
        report.seeded.push(id.to_owned());
    }
    if record.get("parentSession").is_some() {
        report.children += 1;
    }
    let preset = match record.get("agentPreset") {
        Some(Value::String(preset)) => field(preset),
        Some(_) => "(not a string)".into(),
        None => "(none)".into(),
    };
    *report.presets.entry(preset).or_default() += 1;
}

/// Each row's text, read as Rust reads it, and compared with what Rust
/// would write back.
fn diagnose_rows(report: &mut Report, id: &str, rows: &[(i64, String)]) {
    report.raw_events += rows.len();
    let mut entries = Vec::with_capacity(rows.len());
    let mut whole = true;
    for (seq, text) in rows {
        let seq = *seq as u64;
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                whole = false;
                let lone = lone_surrogates(text);
                let Some((value, paths)) = lone else {
                    report.fail(
                        id,
                        "raw row",
                        Some(seq),
                        None,
                        kind_of(&error.to_string()),
                        &error.to_string(),
                    );
                    continue;
                };
                let event_type = type_of(&value);
                report
                    .lone_surrogates
                    .push((id.to_owned(), seq, event_type.clone(), paths));
                report.fail(
                    id,
                    "raw row",
                    Some(seq),
                    Some(&event_type),
                    "lone UTF-16 surrogate",
                    &error.to_string(),
                );
                continue;
            }
        };
        report.raw_rows_parsed += 1;
        let event_type = type_of(&value);
        *report.by_type.entry(event_type.clone()).or_default() += 1;
        if let Some(watched) = WATCHED.iter().find(|watched| **watched == event_type) {
            report
                .watched_sessions
                .entry(watched)
                .or_default()
                .insert(id.to_owned());
        }
        let ignorable = value.get("ignorable") == Some(&Value::Bool(true));
        if !is_known_event_type(&event_type) {
            *report
                .unknown_types
                .entry((event_type.clone(), ignorable))
                .or_default() += 1;
        }
        match serde_json::from_value::<Entry>(value.clone()) {
            Ok(entry) => {
                compare(report, id, seq, &event_type, &value, &entry);
                entries.push(entry);
            }
            Err(error) => {
                whole = false;
                report.fail(
                    id,
                    "raw entry",
                    Some(seq),
                    Some(&event_type),
                    kind_of(&error.to_string()),
                    &error.to_string(),
                );
            }
        }
    }
    if whole && let Err(error) = SessionLog::restore(entries) {
        let (seq, message) = match &error {
            LogError::NotContiguous { found, .. } => (found.0, error.to_string()),
            LogError::Invalid { seq, .. } => (seq.0, error.to_string()),
        };
        let event_type = rows
            .get(seq as usize)
            .and_then(|(_, text)| serde_json::from_str::<Value>(text).ok())
            .map(|value| type_of(&value));
        report.fail(
            id,
            "raw log",
            Some(seq),
            event_type.as_deref(),
            kind_of(&message),
            &message,
        );
    }
}

/// Every place the entry Rust read differs from the stored row, by field
/// path; key order is not a difference.
fn compare(report: &mut Report, id: &str, seq: u64, event_type: &str, raw: &Value, entry: &Entry) {
    let ours = match serde_json::to_value(entry) {
        Ok(ours) => ours,
        Err(error) => {
            report.fail(
                id,
                "write back",
                Some(seq),
                Some(event_type),
                kind_of(&error.to_string()),
                &error.to_string(),
            );
            return;
        }
    };
    let mut found = BTreeSet::new();
    differences(raw, &ours, String::new(), &mut found);
    for (path, kind) in found {
        let slot = report
            .round_trip
            .entry((event_type.to_owned(), path, kind))
            .or_insert_with(|| (0, id.to_owned(), seq));
        slot.0 += 1;
    }
}

fn differences(raw: &Value, ours: &Value, path: String, found: &mut BTreeSet<(String, String)>) {
    match (raw, ours) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                let at = format!("{path}.{}", field(key));
                match right.get(key) {
                    Some(other) => differences(value, other, at, found),
                    None => {
                        found.insert((at, format!("dropped ({})", json_kind(value))));
                    }
                }
            }
            for (key, value) in right {
                if !left.contains_key(key) {
                    found.insert((
                        format!("{path}.{}", field(key)),
                        format!("added ({})", json_kind(value)),
                    ));
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                found.insert((path.clone(), "array length changed".into()));
            }
            for (value, other) in left.iter().zip(right) {
                differences(value, other, format!("{path}[]"), found);
            }
        }
        (Value::Number(left), Value::Number(right)) if left != right => {
            let kind = if left.as_f64() == right.as_f64() {
                "number written differently"
            } else {
                "number changed"
            };
            found.insert((path, kind.into()));
        }
        (left, right) if left == right => {}
        (left, right) if json_kind(left) == json_kind(right) => {
            found.insert((path, format!("{} value changed", json_kind(left))));
        }
        (left, right) => {
            found.insert((
                path,
                format!("{} became {}", json_kind(left), json_kind(right)),
            ));
        }
    }
}

/// The stored row read again with each lone surrogate replaced, and the
/// path of every string that held one; `None` if it still doesn't read.
fn lone_surrogates(text: &str) -> Option<(Value, Vec<String>)> {
    const MARK: &str = "\\u0001\\u0002";
    let bytes = text.as_bytes();
    let hex = |at: usize| -> Option<u16> {
        if bytes.get(at) == Some(&b'\\') && bytes.get(at + 1) == Some(&b'u') {
            u16::from_str_radix(text.get(at + 2..at + 6)?, 16).ok()
        } else {
            None
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut replaced = false;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            match hex(at) {
                Some(0xD800..=0xDBFF) => {
                    if hex(at + 6).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low)) {
                        out.push_str(&text[at..at + 12]);
                        at += 12;
                    } else {
                        out.push_str(MARK);
                        replaced = true;
                        at += 6;
                    }
                }
                Some(0xDC00..=0xDFFF) => {
                    out.push_str(MARK);
                    replaced = true;
                    at += 6;
                }
                _ => {
                    // Any other escape, kept whole.
                    let end = (at + 2).min(bytes.len());
                    out.push_str(&text[at..end]);
                    at = end;
                }
            }
        } else {
            let ch = text[at..].chars().next()?;
            out.push(ch);
            at += ch.len_utf8();
        }
    }
    if !replaced {
        return None;
    }
    let value: Value = serde_json::from_str(&out).ok()?;
    let mut paths = BTreeSet::new();
    marked(&value, String::new(), &mut paths);
    Some((value, paths.into_iter().collect()))
}

fn marked(value: &Value, path: String, paths: &mut BTreeSet<String>) {
    match value {
        Value::String(text) if text.contains("\u{1}\u{2}") => {
            paths.insert(path);
        }
        Value::Object(map) => {
            for (key, value) in map {
                marked(value, format!("{path}.{}", field(key)), paths);
            }
        }
        Value::Array(items) => {
            for item in items {
                marked(item, format!("{path}[]"), paths);
            }
        }
        _ => {}
    }
}

/// A row's `type`, if it looks like one.
fn type_of(value: &Value) -> String {
    value
        .get("type")
        .and_then(Value::as_str)
        .map_or_else(|| "(no type)".into(), field)
}

/// A field name or type as it may be printed: one that doesn't look like
/// a name is masked.
fn field(name: &str) -> String {
    let named = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.' | ':'));
    if named {
        name.to_owned()
    } else {
        "<masked>".into()
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn reason_name(reason: &TurnEndReason) -> &'static str {
    match reason {
        TurnEndReason::Completed => "completed",
        TurnEndReason::Aborted(_) => "aborted",
        TurnEndReason::Blocked => "blocked",
        TurnEndReason::Error(_) => "error",
        TurnEndReason::MaxTokens => "max-tokens",
        TurnEndReason::Interrupted => "interrupted",
        _ => "other",
    }
}

fn error_kind(error: &PersistenceError) -> String {
    let variant = match error {
        PersistenceError::NotFound(_) => "not found",
        PersistenceError::Corruption(_) => "corruption",
        PersistenceError::FormatUnsupported { .. } => "format unsupported",
        PersistenceError::Other(_) => "other",
        _ => "persistence",
    };
    format!("{variant}: {}", kind_of(&error.to_string()))
}

/// A message with quoted strings masked, then numbers and ids folded, so
/// failures of one kind group together.
fn kind_of(message: &str) -> String {
    let masked = mask(message);
    // The part after the session's own words, where the reason is.
    let reason = masked
        .rsplit_once("failed validation: ")
        .map_or(masked.as_str(), |(_, reason)| reason);
    let mut out = String::new();
    let mut digits = false;
    for c in reason.chars() {
        if c.is_ascii_digit() {
            if !digits {
                out.push('N');
            }
            digits = true;
        } else {
            digits = false;
            out.push(c);
        }
    }
    out
}

/// `message` with every double-quoted string masked, and backticked names
/// kept only when they look like names.
fn mask(message: &str) -> String {
    let mut out = String::new();
    let mut chars = message.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut escaped = false;
                for inner in chars.by_ref() {
                    if escaped {
                        escaped = false;
                    } else if inner == '\\' {
                        escaped = true;
                    } else if inner == '"' {
                        break;
                    }
                }
                out.push_str("\"…\"");
            }
            '`' => {
                let mut name = String::new();
                for inner in chars.by_ref() {
                    if inner == '`' {
                        break;
                    }
                    name.push(inner);
                }
                out.push('`');
                out.push_str(&field(&name));
                out.push('`');
            }
            c => out.push(c),
        }
    }
    if out.len() > 400 {
        let mut end = 400;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push('…');
    }
    out
}

/// The seq and type a message names: the store's `(seq N)`, a log's
/// `seq N`, or an entry's `<type> at seq N`.
fn located(message: &str) -> (Option<u64>, Option<String>) {
    let seq = ["(seq ", " at seq ", "seq "].iter().find_map(|marker| {
        let (_, rest) = message.split_once(marker)?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    });
    let event_type = message.split_once(" at seq ").and_then(|(before, _)| {
        let word = before.rsplit([' ', ':']).next()?;
        is_known_event_type(word).then(|| word.to_owned())
    });
    (seq, event_type)
}

fn print_report(report: &Report) {
    println!("\n== Sessions");
    println!("stored: {}", report.stored_sessions);
    match (&report.listed, &report.listed_error) {
        (Some(listed), _) => println!("listed by the store: {listed}"),
        (None, Some(error)) => println!("listing failed: {error}"),
        (None, None) => {}
    }
    println!("stat ok: {}", report.stat_ok);
    println!("opened and read ok: {}", report.read_ok);
    println!(
        "restored, history and projections built: {}",
        report.restored_ok
    );
    println!("events read through the store: {}", report.events_read);
    println!(
        "raw rows: {}, of which parsed as JSON: {}",
        report.raw_events, report.raw_rows_parsed
    );
    println!("history route wire events: {}", report.wire_events);
    println!(
        "model history messages: {:?}; sessions with a system prompt: {}",
        report.history_messages, report.history_with_system
    );
    println!("model selection on open: {:?}", report.selections);
    println!("projection views (sessions): {:?}", report.projection_views);
    println!(
        "inbox projections that stopped on an invalid splice: {:?}",
        report.inbox_invalid
    );
    println!("panics: {:?}", report.panics);

    println!("\n== Failures ({})", report.failures.len());
    let mut groups: BTreeMap<&str, Vec<&Failure>> = BTreeMap::new();
    for failure in &report.failures {
        groups.entry(&failure.kind).or_default().push(failure);
    }
    for (kind, failures) in groups {
        println!("-- {kind} ({})", failures.len());
        for failure in failures {
            println!(
                "   {} [{}] seq {} type {}: {}",
                failure.session,
                failure.stage,
                failure.seq.map_or("-".into(), |seq| seq.to_string()),
                failure.event_type.as_deref().unwrap_or("-"),
                failure.message
            );
        }
    }

    println!("\n== Event types (raw rows)");
    for (event_type, count) in &report.by_type {
        let known = if is_known_event_type(event_type) {
            ""
        } else {
            "  (unknown to dsh v4)"
        };
        println!("   {event_type}: {count}{known}");
    }
    println!(
        "kept as passthrough (raw JSON, untyped): {:?}",
        report.passthrough_types
    );
    println!(
        "unknown types (type, ignorable): {:?}",
        report.unknown_types
    );
    for watched in WATCHED {
        let sessions = report
            .watched_sessions
            .get(watched)
            .map_or(0, BTreeSet::len);
        println!(
            "   {watched}: {} events in {sessions} sessions",
            report.by_type.get(watched).copied().unwrap_or(0)
        );
    }

    println!("\n== Lone surrogates ({})", report.lone_surrogates.len());
    for (session, seq, event_type, paths) in &report.lone_surrogates {
        println!("   {session} seq {seq} {event_type}: {paths:?}");
    }

    println!("\n== Headers");
    println!("keys: {:?}", report.header_keys);
    println!("delegationDepth values: {:?}", report.delegation_depth);
    println!("isSeeded true: {} {:?}", report.seeded.len(), report.seeded);
    println!(
        "inherited_event_count above 0: {}",
        report.inherited_nonzero
    );
    println!("parentSession present: {}", report.children);
    println!("agentPreset: {:?}", report.presets);

    println!("\n== What resume would write on open (not written)");
    println!(
        "session/end-seed appended: {}; log already ends with one: {}",
        report.resume_end_seed, report.ends_with_end_seed
    );
    println!(
        "sessions with a turn left open, closed by resume: {} {:?}",
        report.resume_closers.len(),
        report.resume_closers
    );
    println!("last turn's end: {:?}", report.last_turn);

    println!(
        "\n== Read differently: stored row vs Rust's entry written back ({} kinds)",
        report.round_trip.len()
    );
    for ((event_type, path, kind), (count, session, seq)) in &report.round_trip {
        println!("   {event_type} {path}: {kind} x{count} (first: {session} seq {seq})");
    }

    println!(
        "\n== main-agent root chats whose last turn completed ({}), newest first",
        report.candidates.len()
    );
    for candidate in report.candidates.iter().take(15) {
        println!(
            "   {} createdAt {} events {} turns {} last event time {}",
            candidate.session,
            candidate.created_at,
            candidate.events,
            candidate.turns,
            candidate.last_time
        );
    }
}

/// The helpers that keep content out of the report, checked without a
/// database.
mod helpers {
    use serde_json::json;

    use super::*;

    #[test]
    fn quoted_strings_and_odd_names_are_masked() {
        assert_eq!(
            mask(r#"invalid type: string "my \"secret\" note", expected `turn` or `a b`"#),
            "invalid type: string \"…\", expected `turn` or `<masked>`"
        );
        assert_eq!(
            kind_of(
                r#"stored session "s" failed validation: turn/end at seq 12: missing field `turn`"#
            ),
            "turn/end at seq N: missing field `turn`"
        );
        assert_eq!(field("tool/call"), "tool/call");
        assert_eq!(field("two words"), "<masked>");
    }

    #[test]
    fn a_lone_surrogate_is_found_by_its_path_and_a_pair_is_not() {
        let text = r#"{"type":"user/message","data":{"content":[{"text":"a\ud800b"},{"text":"😀"}],"x":"\\ud800"}}"#;
        assert!(serde_json::from_str::<Value>(text).is_err());
        let (value, paths) = lone_surrogates(text).expect("it reads once replaced");
        assert_eq!(type_of(&value), "user/message");
        assert_eq!(paths, [".data.content[].text"]);
        assert!(lone_surrogates(r#"{"text":"😀 \\ud800"}"#).is_none());
    }

    #[test]
    fn differences_are_named_by_path_without_values() {
        let mut found = BTreeSet::new();
        differences(
            &json!({ "a": 1, "b": null, "c": [{ "d": "x" }], "e": 1 }),
            &json!({ "e": 1.0, "c": [{ "d": "y" }], "a": 1, "f": true }),
            String::new(),
            &mut found,
        );
        let found: Vec<(&str, &str)> = found
            .iter()
            .map(|(path, kind)| (path.as_str(), kind.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (".b", "dropped (null)"),
                (".c[].d", "string value changed"),
                (".e", "number written differently"),
                (".f", "added (boolean)"),
            ]
        );
    }

    #[test]
    fn a_failure_is_located_by_seq_and_type() {
        assert_eq!(
            located("stored session \"s\" failed validation: tool/call at seq 7: bad"),
            (Some(7), Some("tool/call".to_owned()))
        );
        assert_eq!(
            located("session \"s\" contains event type \"x/y\" (seq 3) unknown"),
            (Some(3), None)
        );
    }
}
