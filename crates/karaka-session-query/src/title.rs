//! A session's title, folded from its log. (dsh: `foldSessionTitle` and
//! `SessionTitleSnapshot` in `session/session-title/src/index.ts:209-298`
//! and `types.ts`.)
//!
//! Only the fold is ported: the title service that writes `session/title`
//! events, and its providers, are not.

use karaka_session::{Entry, Seq, SessionEvent, Time};
use serde_json::Value;

use crate::SessionQueryError;

/// Who gave a title. (dsh: `SessionTitleSource`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionTitleSource {
    /// dsh's built-in fallback.
    Fallback,
    /// A registered title provider, and the model it used, if it said.
    Provider {
        provider: String,
        model: Option<SessionTitleModel>,
    },
    /// A person's rename, which pins the title.
    User,
}

/// The model route that produced a title. (dsh:
/// `SessionTitleModelIdentity`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTitleModel {
    pub provider: String,
    pub model: String,
}

/// The latest title, with its event's seq and time. (dsh:
/// `SessionTitleSnapshot`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTitleSnapshot {
    pub title: String,
    /// The `user/message` seqs it was made from; empty for a rename.
    pub message_seqs: Vec<Seq>,
    pub source: SessionTitleSource,
    pub event_seq: Seq,
    pub updated_at: Time,
}

/// The last `session/title` event's title, or `None` without one. (dsh:
/// `foldSessionTitle`.)
///
/// # Errors
///
/// A `session/title` event whose data isn't a title:
/// `stored session title at seq N is malformed: …`
/// (`SESSION_QUERY_CORRUPT_SESSION`). dsh doesn't check it; its copy of the
/// source throws on a kind it doesn't know.
pub fn fold_title(events: &[Entry]) -> Result<Option<SessionTitleSnapshot>, SessionQueryError> {
    let Some((entry, data)) = events.iter().rev().find_map(|entry| match &entry.event {
        SessionEvent::Passthrough(passthrough) if passthrough.event_type == "session/title" => {
            Some((entry, &passthrough.data))
        }
        _ => None,
    }) else {
        return Ok(None);
    };
    let malformed = |detail: &str| SessionQueryError {
        message: format!(
            "stored session title at seq {} is malformed: {detail}",
            entry.seq
        ),
        code: "SESSION_QUERY_CORRUPT_SESSION",
    };
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("title must be a string"))?;
    let message_seqs = data
        .get("messageSeqs")
        .and_then(Value::as_array)
        .and_then(|seqs| {
            seqs.iter()
                .map(|seq| seq.as_u64().map(Seq))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| malformed("messageSeqs must be a list of seqs"))?;
    let source = data
        .get("source")
        .ok_or_else(|| malformed("source is missing"))?;
    let text = |key: &str, value: &Value| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| malformed(&format!("source {key} must be a string")))
    };
    let source = match source.get("kind").and_then(Value::as_str) {
        Some("fallback") => SessionTitleSource::Fallback,
        Some("user") => SessionTitleSource::User,
        Some("provider") => SessionTitleSource::Provider {
            provider: text("provider", source)?,
            model: match source.get("model") {
                None => None,
                Some(model) => Some(SessionTitleModel {
                    provider: text("provider", model)?,
                    model: text("model", model)?,
                }),
            },
        },
        _ => return Err(malformed("source kind is not fallback, provider or user")),
    };
    Ok(Some(SessionTitleSnapshot {
        title: title.to_owned(),
        message_seqs,
        source,
        event_seq: entry.seq,
        updated_at: entry.time,
    }))
}
