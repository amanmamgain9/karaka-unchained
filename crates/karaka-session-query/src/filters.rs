//! Filters over sessions and over events' text, the same for every
//! backend. (dsh: `session-query/src/filters.ts`.)
//!
//! A list of filters is ANDed; the values within one filter are ORed.
//! dsh checks each filter's shape at run time (`must be an array of
//! strings` and the rest); here the types carry those, and the checks left
//! are the ranges' and the text's.

use regex::Regex;

use karaka_session::SessionId;

use crate::tracing::{SessionEventDocument, is_js_space, js_trim};
use crate::{EventSurface, SessionQueryError, SessionRecord};

/// An inclusive interval; either end may be open. (dsh:
/// `SessionResultRange`.) Numbers, as dsh's are, so its finiteness check
/// stays.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Range {
    pub from: Option<f64>,
    pub to: Option<f64>,
}

impl Range {
    fn check(&self, name: &str) -> Result<(), SessionQueryError> {
        if self.from.is_some_and(|from| !from.is_finite()) {
            return Err(invalid(&format!("{name} filter from must be finite")));
        }
        if self.to.is_some_and(|to| !to.is_finite()) {
            return Err(invalid(&format!("{name} filter to must be finite")));
        }
        if let (Some(from), Some(to)) = (self.from, self.to)
            && from > to
        {
            return Err(invalid(&format!(
                "{name} filter from must be less than or equal to to"
            )));
        }
        Ok(())
    }

    fn contains(&self, value: f64) -> bool {
        self.from.is_none_or(|from| value >= from) && self.to.is_none_or(|to| value <= to)
    }
}

/// Where a session can be read from. (dsh: `SessionAvailability`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Live,
    Persisted,
}

/// One session predicate. (dsh: `SessionResultFilter`.)
#[derive(Clone, Debug, PartialEq)]
pub enum SessionFilter {
    Id(Vec<SessionId>),
    /// `None` matches a session without a working directory.
    Cwd(Vec<Option<String>>),
    CreatedAt(Range),
    /// `None` matches a session without a parent.
    Parent(Vec<Option<SessionId>>),
    Availability(Vec<Availability>),
}

/// One event predicate. (dsh: `SessionEventResultFilter`.)
#[derive(Clone, Debug, PartialEq)]
pub enum EventFilter {
    Seq(Range),
    Time(Range),
    /// Event types, such as `user/message`.
    Type(Vec<String>),
    Surface(Vec<EventSurface>),
    /// A literal, case-insensitive match of the event's text, any run of
    /// whitespace matching any other.
    Text(String),
}

/// Checks the filters before any read, as dsh's
/// `materializeSessionResultFilters` does.
pub(crate) fn check_session_filters(filters: &[SessionFilter]) -> Result<(), SessionQueryError> {
    for filter in filters {
        if let SessionFilter::CreatedAt(range) = filter {
            range.check("created-at")?;
        }
    }
    Ok(())
}

/// Checks the filters before any read, as dsh's
/// `materializeSessionEventResultFilters` does; the text is checked when
/// it is compiled, after the read.
pub(crate) fn check_event_filters(filters: &[EventFilter]) -> Result<(), SessionQueryError> {
    for filter in filters {
        match filter {
            EventFilter::Seq(range) => range.check("seq")?,
            EventFilter::Time(range) => range.check("time")?,
            _ => {}
        }
    }
    Ok(())
}

/// The records every filter accepts, in their order. (dsh:
/// `filterSessionResults`.)
pub(crate) fn filter_sessions(
    records: Vec<SessionRecord>,
    filters: &[SessionFilter],
) -> Vec<SessionRecord> {
    records
        .into_iter()
        .filter(|record| {
            filters.iter().all(|filter| match filter {
                SessionFilter::Id(ids) => ids.contains(&record.header.id),
                SessionFilter::Cwd(cwds) => cwds.contains(&record.header.cwd),
                SessionFilter::CreatedAt(range) => range.contains(record.header.created_at as f64),
                SessionFilter::Parent(parents) => parents.contains(&record.header.parent_session),
                SessionFilter::Availability(values) => values.iter().any(|value| match value {
                    Availability::Live => record.live,
                    Availability::Persisted => record.persisted,
                }),
            })
        })
        .collect()
}

/// The documents every filter accepts, in their order. (dsh:
/// `filterSessionEventDocuments`.)
pub(crate) fn filter_events(
    documents: Vec<SessionEventDocument>,
    filters: &[EventFilter],
) -> Result<Vec<SessionEventDocument>, SessionQueryError> {
    enum Predicate<'a> {
        Filter(&'a EventFilter),
        Text(Regex),
    }
    let predicates = filters
        .iter()
        .map(|filter| match filter {
            EventFilter::Text(text) => compile_text_filter(text).map(Predicate::Text),
            filter => Ok(Predicate::Filter(filter)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(documents
        .into_iter()
        .filter(|document| {
            let record = &document.record;
            predicates.iter().all(|predicate| match predicate {
                Predicate::Text(pattern) => pattern.is_match(&document.text),
                Predicate::Filter(EventFilter::Seq(range)) => range.contains(record.seq.0 as f64),
                Predicate::Filter(EventFilter::Time(range)) => range.contains(record.time.0 as f64),
                Predicate::Filter(EventFilter::Type(types)) => types.contains(&record.event_type),
                Predicate::Filter(EventFilter::Surface(surfaces)) => {
                    surfaces.contains(&record.surface)
                }
                Predicate::Filter(EventFilter::Text(_)) => unreachable!("compiled above"),
            })
        })
        .collect())
}

/// dsh's `compileSessionTextFilter`: the trimmed text's words, each
/// literal, joined by runs of whitespace, matched case-insensitively. The
/// `regex` crate's `(?i)` folds case by Unicode's simple folding, as the
/// `iu` flags do.
///
/// # Errors
///
/// Text with nothing but whitespace: `session text filter must contain
/// non-whitespace text` (`SESSION_QUERY_INVALID_FILTER`).
pub fn compile_text_filter(text: &str) -> Result<Regex, SessionQueryError> {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return Err(invalid("text filter must contain non-whitespace text"));
    }
    let pattern = trimmed
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(JS_SPACES);
    Regex::new(&format!("(?i){pattern}")).map_err(|error| SessionQueryError {
        message: format!("session text filter is too large: {error}"),
        code: "SESSION_QUERY_INVALID_FILTER",
    })
}

/// One or more of JavaScript's `\s`, as [`is_js_space`] lists them.
const JS_SPACES: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]+";

fn invalid(detail: &str) -> SessionQueryError {
    SessionQueryError {
        message: format!("session {detail}"),
        code: "SESSION_QUERY_INVALID_FILTER",
    }
}
