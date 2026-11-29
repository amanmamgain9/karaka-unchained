//! One fold of a log, and what is read from it: event records, the
//! surface, an event's relationships, a session's lineage, and the text of
//! events. (dsh: `session-query/src/tracing.ts`, `documents.ts` and
//! `extraction.ts`.)

use std::collections::{BTreeMap, HashMap, HashSet};

use karaka_session::{
    ContentBlock, Entry, Seq, SessionEvent, SessionHeader, SessionId, SessionLog, TurnEndReason,
};
use serde_json::Value;

use crate::{EventSurface, SessionEventRecord, SessionQueryError, SessionRecord};

/// A log folded once. (dsh: `EventLogAnalysis`.)
pub(crate) struct Analysis {
    pub log: SessionLog,
    pub records: Vec<SessionEventRecord>,
    /// The replacement that took each shadowed node out.
    pub replaced_by: HashMap<Seq, Seq>,
    /// The nodes each replacement took out.
    pub replaced_event_seqs: HashMap<Seq, Vec<Seq>>,
}

/// Folds `events` and classifies each one. (dsh: `analyzeEventLog`.)
pub(crate) fn analyze(id: &SessionId, events: &[Entry]) -> Result<Analysis, SessionQueryError> {
    let log = SessionLog::restore(events.iter().cloned()).map_err(|error| SessionQueryError {
        message: format!("invalid session surface: {error}"),
        code: "SESSION_QUERY_INVALID_SURFACE",
    })?;
    let current: HashSet<Seq> = log.surface_nodes().iter().copied().collect();
    let mut replaced_by = HashMap::new();
    let mut replaced_event_seqs = HashMap::new();
    for replacement in log.surface_replacements() {
        replaced_event_seqs.insert(replacement.seq, replacement.shadowed.clone());
        for shadowed in &replacement.shadowed {
            replaced_by.insert(*shadowed, replacement.seq);
        }
    }
    let records = events
        .iter()
        .map(|entry| SessionEventRecord {
            session_id: id.clone(),
            seq: entry.seq,
            event_type: entry.event.event_type().to_owned(),
            time: entry.time,
            surface: if current.contains(&entry.seq) {
                EventSurface::Current
            } else if replaced_by.contains_key(&entry.seq) {
                EventSurface::Shadowed
            } else {
                EventSurface::LogOnly
            },
        })
        .collect();
    Ok(Analysis {
        log,
        records,
        replaced_by,
        replaced_event_seqs,
    })
}

/// An event's direct relationships. (dsh: `SessionEventTrace`, with the
/// header of `SessionEventTraceObservation`.)
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEventTrace {
    /// The header read with the log the trace came from.
    pub session: SessionHeader,
    pub target: SessionEventRecord,
    /// The replacement that took the target out, if one did.
    pub replaced_by: Option<Seq>,
    /// Each replacement in turn, from the first to the last.
    pub replacement_chain: Vec<Seq>,
    /// The nodes the target took out, when it was a replacement.
    pub replaced_event_seqs: Vec<Seq>,
    /// The earlier events the target cites, in its order.
    pub source_event_seqs: Vec<Seq>,
    /// The later events that cite the target, in log order.
    pub derived_event_seqs: Vec<Seq>,
}

/// `session "x" has no event at seq N`. (dsh:
/// `SESSION_QUERY_EVENT_NOT_FOUND`.)
pub(crate) fn no_event(id: &SessionId, seq: Seq) -> SessionQueryError {
    SessionQueryError {
        message: format!("session \"{id}\" has no event at seq {seq}"),
        code: "SESSION_QUERY_EVENT_NOT_FOUND",
    }
}

/// The target's relationships, after one fold of the whole log. (dsh:
/// `traceEvent`.)
pub(crate) fn trace_event(
    id: &SessionId,
    header: SessionHeader,
    events: &[Entry],
    seq: Seq,
) -> Result<SessionEventTrace, SessionQueryError> {
    let Some(target) = usize::try_from(seq.0)
        .ok()
        .and_then(|index| events.get(index))
        .filter(|entry| entry.seq == seq)
    else {
        return Err(no_event(id, seq));
    };
    let mut analysis = analyze(id, events)?;
    let mut replacement_chain = Vec::new();
    let mut replacement = analysis.replaced_by.get(&seq).copied();
    while let Some(next) = replacement {
        replacement_chain.push(next);
        replacement = analysis.replaced_by.get(&next).copied();
    }
    let derived_event_seqs = events
        .iter()
        .filter(|entry| entry.seq > seq && sources(entry).contains(&seq))
        .map(|entry| entry.seq)
        .collect();
    Ok(SessionEventTrace {
        session: header,
        target: analysis.records.swap_remove(seq.0 as usize),
        replaced_by: analysis.replaced_by.get(&seq).copied(),
        replacement_chain,
        replaced_event_seqs: analysis
            .replaced_event_seqs
            .remove(&seq)
            .unwrap_or_default(),
        source_event_seqs: sources(target),
        derived_event_seqs,
    })
}

/// The events an entry cites. (dsh: `eventSources`, `sourceEventSeqs ??
/// []`.) An unknown event marked ignorable may carry any value there; one
/// that isn't a list of seqs cites nothing.
fn sources(entry: &Entry) -> Vec<Seq> {
    match &entry.event {
        SessionEvent::SystemMessage { surface, .. }
        | SessionEvent::DeveloperMessage { surface, .. }
        | SessionEvent::UserMessage { surface, .. }
        | SessionEvent::ToolResult { surface, .. } => surface.sources.clone(),
        SessionEvent::Passthrough(passthrough) => match &passthrough.source_event_seqs {
            Some(Value::Array(seqs)) => seqs.iter().filter_map(Value::as_u64).map(Seq).collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// A session's known ancestors and descendants. (dsh:
/// `SessionLineageTrace`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLineageTrace {
    pub target: SessionRecord,
    /// The known parents, from the immediate one outward.
    pub ancestors: Vec<SessionRecord>,
    /// The target's children, each with its own descendants.
    pub descendants: Vec<SessionLineageNode>,
    pub lineage: Lineage,
}

/// Whether the whole parent chain is known. (dsh: the trace's `complete`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lineage {
    /// It is; `root` is at its top, the target itself without parents.
    Complete { root: SessionRecord },
    /// It leaves the corpus at this parent. (dsh: `unresolvedParentId`.)
    Partial { unresolved_parent_id: SessionId },
}

/// One descendant and its own. (dsh: `SessionLineageNode`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLineageNode {
    pub session: SessionRecord,
    pub descendants: Vec<SessionLineageNode>,
}

/// The target's lineage among `records`. (dsh: `traceSession`.)
pub(crate) fn trace_session(
    records: &[SessionRecord],
    id: &SessionId,
) -> Result<SessionLineageTrace, SessionQueryError> {
    let by_id: HashMap<&SessionId, &SessionRecord> = records
        .iter()
        .map(|record| (&record.header.id, record))
        .collect();
    let Some(target) = by_id.get(id) else {
        return Err(crate::corpus::not_found(id));
    };
    let mut ancestors: Vec<SessionRecord> = Vec::new();
    let mut seen: HashSet<&SessionId> = HashSet::from([id]);
    let mut unresolved = None;
    let mut parent_id = target.header.parent_session.as_ref();
    while let Some(parent) = parent_id {
        if !seen.insert(parent) {
            return Err(SessionQueryError {
                message: format!("session lineage contains a cycle at \"{parent}\""),
                code: "SESSION_QUERY_INVALID_LINEAGE",
            });
        }
        let Some(record) = by_id.get(parent) else {
            unresolved = Some(parent.clone());
            break;
        };
        ancestors.push((*record).clone());
        parent_id = record.header.parent_session.as_ref();
    }
    let mut children: BTreeMap<&SessionId, Vec<&SessionRecord>> = BTreeMap::new();
    for record in records {
        if let Some(parent) = &record.header.parent_session {
            children.entry(parent).or_default().push(record);
        }
    }
    // dsh: `a.createdAt - b.createdAt || a.id.localeCompare(b.id)`.
    for list in children.values_mut() {
        list.sort_by(|a, b| {
            a.header
                .created_at
                .cmp(&b.header.created_at)
                .then_with(|| a.header.id.cmp(&b.header.id))
        });
    }
    let lineage = match unresolved {
        Some(unresolved_parent_id) => Lineage::Partial {
            unresolved_parent_id,
        },
        None => Lineage::Complete {
            root: ancestors.last().unwrap_or(*target).clone(),
        },
    };
    Ok(SessionLineageTrace {
        target: (*target).clone(),
        descendants: descendants(&children, id),
        ancestors,
        lineage,
    })
}

/// `id`'s children, each with theirs. The target's ancestry has no cycle,
/// so neither do its descendants: each session has one parent.
fn descendants(
    children: &BTreeMap<&SessionId, Vec<&SessionRecord>>,
    id: &SessionId,
) -> Vec<SessionLineageNode> {
    children
        .get(id)
        .into_iter()
        .flatten()
        .map(|child| SessionLineageNode {
            session: (*child).clone(),
            descendants: descendants(children, &child.header.id),
        })
        .collect()
}

/// One event's record and its text. (dsh: `SessionEventSearchDocument`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEventDocument {
    pub record: SessionEventRecord,
    /// The event's text, as [`event_text`] gives it; never empty.
    pub text: String,
}

/// A document for each event with text. (dsh:
/// `buildSessionEventSearchDocuments`.)
pub(crate) fn documents(
    id: &SessionId,
    events: &[Entry],
) -> Result<Vec<SessionEventDocument>, SessionQueryError> {
    let analysis = analyze(id, events)?;
    Ok(analysis
        .records
        .into_iter()
        .zip(events)
        .filter_map(|(record, entry)| {
            let text = event_text(&entry.event);
            (!text.is_empty()).then_some(SessionEventDocument { record, text })
        })
        .collect())
}

/// The text worth finding in one event; empty for the structural ones,
/// request envelopes, embedded streams and types without one. (dsh:
/// `extractSessionEventText`.)
pub fn event_text(event: &SessionEvent) -> String {
    match event {
        SessionEvent::UserMessage { message, .. } => content_text(&message.content),
        SessionEvent::AssistantMessage { data, .. } => content_text(&data.message.content),
        SessionEvent::ToolCall(call) => join([call.name.as_str(), call.arguments.as_str()]),
        SessionEvent::ToolResult { data, .. } => {
            let content = content_text(&data.message.content);
            let error = data.error.as_ref();
            join([
                content.as_str(),
                error.map_or("", |error| error.name.as_str()),
                error.map_or("", |error| error.code.as_str()),
            ])
        }
        SessionEvent::TurnEnd(end) => match &end.reason {
            TurnEndReason::Error(failure) => join(["error", failure.message.as_str()]),
            TurnEndReason::Aborted(_) => "aborted".into(),
            TurnEndReason::MaxTokens => "max-tokens".into(),
            TurnEndReason::Interrupted => "interrupted".into(),
            _ => String::new(),
        },
        // dsh's `todo/write`, which Karaka keeps as it was read.
        SessionEvent::Passthrough(passthrough) if passthrough.event_type == "todo/write" => {
            let todos = passthrough.data.get("todos").and_then(Value::as_array);
            let parts: Vec<&str> = todos
                .into_iter()
                .flatten()
                .flat_map(|todo| ["status", "content"].map(|key| todo.get(key)))
                .map(|part| part.and_then(Value::as_str).unwrap_or(""))
                .collect();
            join(parts)
        }
        _ => String::new(),
    }
}

fn content_text(content: &[ContentBlock]) -> String {
    join(content.iter().flat_map(|block| match block {
        ContentBlock::Text(text) => vec![text.text.as_str()],
        ContentBlock::ToolCall(call) => vec![call.name.as_str(), call.arguments.as_str()],
        _ => Vec::new(),
    }))
}

/// dsh's `joinText`: each part trimmed, the empty ones left out, the rest
/// on their own lines.
fn join<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// JavaScript's whitespace and line terminators, which `trim()` and the
/// `u` flag's `\s` match. Rust's `char::is_whitespace` differs in two:
/// it takes U+0085 and leaves U+FEFF.
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}
