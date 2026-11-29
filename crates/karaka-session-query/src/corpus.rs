//! The live-preferred corpus: every session the store and storage know,
//! each read from the live store when it is there. (dsh: `SessionCorpus`,
//! `session-query/src/corpus.ts`, with `readColdSessionLog` from
//! `cold-read.ts` and `assertSessionHeadersCompatible` from `sources.ts`.)

use std::collections::{BTreeMap, HashMap};

use futures_util::stream::{self, StreamExt};

use karaka_session::{
    Entry, Session, SessionHeader, SessionId, SessionStore, interrupted_turn_closers,
};
use karaka_session_persistence::{
    PersistenceError, SessionAccess, SessionPersistence, SessionSnapshot,
};

use crate::{SessionQueryError, SessionRecord};

/// One session's header and log, as one read saw them. (dsh:
/// `LogicalSession`.)
pub(crate) struct LogicalSession {
    pub header: SessionHeader,
    pub inherited_event_count: u64,
    pub events: Vec<Entry>,
}

/// Every session, newest first, live ones over stored ones. (dsh:
/// `SessionCorpus.listSessions`.)
pub(crate) async fn list_sessions(
    store: &SessionStore,
    persistence: Option<&dyn SessionPersistence>,
) -> Result<Vec<SessionRecord>, SessionQueryError> {
    let persisted = match persistence {
        Some(persistence) => list_persisted(persistence).await?,
        None => Vec::new(),
    };
    let mut records: BTreeMap<SessionId, SessionRecord> = persisted
        .into_iter()
        .map(|snapshot| {
            let record = SessionRecord {
                live: false,
                persisted: true,
                format_status: snapshot.format_status,
                header: snapshot.header,
            };
            (record.header.id.clone(), record)
        })
        .collect();
    for id in store.list() {
        // Gone since the store listed it.
        let Some(session) = store.get(&id) else {
            continue;
        };
        let durable = records.get(&id);
        if let Some(durable) = durable {
            check_compatible(session.header(), &durable.header)?;
        }
        let record = SessionRecord {
            header: session.header().clone(),
            live: true,
            persisted: durable.is_some(),
            format_status: Some(karaka_session_persistence::FormatStatus::Current),
        };
        records.insert(id, record);
    }
    let mut records: Vec<SessionRecord> = records.into_values().collect();
    // dsh: `b.createdAt - a.createdAt || a.id.localeCompare(b.id)`; ids
    // compare by their bytes here.
    records.sort_by(|a, b| {
        b.header
            .created_at
            .cmp(&a.header.created_at)
            .then_with(|| a.header.id.cmp(&b.header.id))
    });
    Ok(records)
}

/// One session, live first; else stored, if storage lists it. (dsh:
/// `SessionCorpus.load`.)
pub(crate) async fn load(
    store: &SessionStore,
    persistence: Option<&dyn SessionPersistence>,
    id: &SessionId,
) -> Result<LogicalSession, SessionQueryError> {
    if let Some(session) = store.get(id) {
        return Ok(snapshot_live(&session));
    }
    let Some(persistence) = persistence else {
        return Err(not_found(id));
    };
    let Some(listed) = list_persisted(persistence)
        .await?
        .into_iter()
        .find(|snapshot| snapshot.header.id == *id)
    else {
        return Err(not_found(id));
    };
    let loaded = inspect_persisted(persistence, id).await?;
    // Attached meanwhile: the live store is the fresher source.
    if let Some(session) = store.get(id) {
        return Ok(snapshot_live(&session));
    }
    check_compatible(&loaded.header, &listed.header)?;
    Ok(loaded)
}

/// One result per unique id, in first-seen order: each session's log,
/// borrowed by `project` only for its call, from one storage listing, with
/// at most `concurrency` stored reads at once. A failure stays with its
/// session. (dsh: `SessionCorpus.projectMany`.)
pub(crate) async fn project_many<T>(
    store: &SessionStore,
    persistence: Option<&dyn SessionPersistence>,
    ids: &[SessionId],
    concurrency: usize,
    project: impl Fn(&LogicalSession) -> Result<T, SessionQueryError>,
) -> Vec<(SessionId, Result<T, SessionQueryError>)> {
    let mut unique: Vec<&SessionId> = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    let mut results: HashMap<&SessionId, Result<T, SessionQueryError>> = HashMap::new();
    let mut unresolved: Vec<&SessionId> = Vec::new();
    for id in &unique {
        match store.get(id) {
            Some(session) => {
                results.insert(id, project(&snapshot_live(&session)));
            }
            None => unresolved.push(id),
        }
    }
    if !unresolved.is_empty() {
        match persistence {
            None => {
                for id in unresolved {
                    results.insert(id, Err(not_found(id)));
                }
            }
            Some(persistence) => match list_persisted(persistence).await {
                Err(error) => {
                    for id in unresolved {
                        results.insert(id, Err(error.clone()));
                    }
                }
                Ok(listed) => {
                    let listed: HashMap<SessionId, SessionHeader> = listed
                        .into_iter()
                        .map(|snapshot| (snapshot.header.id.clone(), snapshot.header))
                        .collect();
                    let project = &project;
                    let listed = &listed;
                    let resolved: Vec<_> = stream::iter(unresolved.iter().copied())
                        .map(|id| async move {
                            let result =
                                resolve_persisted(store, persistence, listed.get(id), id, project)
                                    .await;
                            (id, result)
                        })
                        .buffered(concurrency.max(1))
                        .collect()
                        .await;
                    results.extend(resolved);
                }
            },
        }
    }
    unique
        .into_iter()
        .map(|id| {
            let result = results.remove(id).unwrap_or_else(|| Err(not_found(id)));
            (id.clone(), result)
        })
        .collect()
}

/// One session [`project_many`] didn't find live: stored, if the listing
/// has it, unless it was attached meanwhile. (dsh: `resolvePersisted`.)
async fn resolve_persisted<T>(
    store: &SessionStore,
    persistence: &dyn SessionPersistence,
    listed: Option<&SessionHeader>,
    id: &SessionId,
    project: &impl Fn(&LogicalSession) -> Result<T, SessionQueryError>,
) -> Result<T, SessionQueryError> {
    let Some(listed) = listed else {
        // Attached since the store was asked.
        return match store.get(id) {
            Some(session) => project(&snapshot_live(&session)),
            None => Err(not_found(id)),
        };
    };
    let loaded = inspect_persisted(persistence, id).await?;
    if let Some(session) = store.get(id) {
        return project(&snapshot_live(&session));
    }
    check_compatible(&loaded.header, listed)?;
    project(&loaded)
}

/// A stored log, read cold, with storage's failures in dsh's words. (dsh:
/// `inspectPersisted`.)
async fn inspect_persisted(
    persistence: &dyn SessionPersistence,
    id: &SessionId,
) -> Result<LogicalSession, SessionQueryError> {
    read_cold(persistence, id)
        .await
        .map_err(|error| match error {
            PersistenceError::Corruption(_) => SessionQueryError {
                message: format!("stored session \"{id}\" is corrupt: {error}"),
                code: "SESSION_QUERY_CORRUPT_SESSION",
            },
            error => SessionQueryError {
                message: format!("failed to read stored session \"{id}\": {error}"),
                code: "SESSION_QUERY_PERSISTENCE_FAILED",
            },
        })
}

/// `session "x" not found`. (dsh: `notFound`.)
pub(crate) fn not_found(id: &SessionId) -> SessionQueryError {
    SessionQueryError {
        message: format!("session \"{id}\" not found"),
        code: "SESSION_QUERY_SESSION_NOT_FOUND",
    }
}

async fn list_persisted(
    persistence: &dyn SessionPersistence,
) -> Result<Vec<SessionSnapshot>, SessionQueryError> {
    persistence.list().await.map_err(|error| SessionQueryError {
        message: format!("session persistence listing failed: {error}"),
        code: "SESSION_QUERY_PERSISTENCE_FAILED",
    })
}

/// A stored log, read without owning or changing it, with an interrupted
/// last turn closed in memory. (dsh: `readColdSessionLog`.)
async fn read_cold(
    persistence: &dyn SessionPersistence,
    id: &SessionId,
) -> Result<LogicalSession, PersistenceError> {
    let handle = persistence.open(id, SessionAccess::Read).await?;
    let header = handle.header().clone();
    let inherited_event_count = handle.inherited_event_count();
    let mut events = match handle.read(0, None).await {
        Ok(events) => events,
        Err(error) => {
            // The read failure is the cause worth telling.
            let _ = handle.close().await;
            return Err(error);
        }
    };
    handle.close().await?;
    let closers = interrupted_turn_closers(&events);
    events.extend(closers);
    Ok(LogicalSession {
        header,
        inherited_event_count,
        events,
    })
}

fn snapshot_live(session: &Session) -> LogicalSession {
    LogicalSession {
        header: session.header().clone(),
        inherited_event_count: session.inherited_event_count(),
        events: session.events(),
    }
}

/// Refuses two headers that can't be the same session. (dsh:
/// `assertSessionHeadersCompatible`.)
fn check_compatible(a: &SessionHeader, b: &SessionHeader) -> Result<(), SessionQueryError> {
    if a.id != b.id
        || a.created_at != b.created_at
        || a.cwd != b.cwd
        || a.parent_session != b.parent_session
        || a.is_seeded != b.is_seeded
        || a.delegation_depth != b.delegation_depth
    {
        return Err(SessionQueryError {
            message: format!("session source headers conflict for session \"{}\"", a.id),
            code: "SESSION_QUERY_SOURCE_CONFLICT",
        });
    }
    Ok(())
}
