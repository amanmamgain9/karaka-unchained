//! `session-query-sqlite`'s config, checked as dsh checks it. (dsh:
//! `resolveConfig`, `session-query-sqlite/src/index.ts:1019-1063`.)
//!
//! dsh's base bundle and Karaka's TypeScript profile both mount it with
//! `path: ':memory:'` and `openAt: never` (`bundle/base/cordis.patch.yml:
//! 157-161`): full-text search is off, SQLite is never opened, and the
//! exact reads stay. Karaka has no SQLite index yet, so `never` is the only
//! `openAt` it starts with; the other two are refused when the row loads.

use std::fmt;

use serde_json::{Map, Value};

use crate::SessionQueryError;

/// dsh's page size when a request names none (`index.ts:79`).
pub const DEFAULT_LIMIT: u64 = 20;
/// dsh's largest page (`index.ts:81`).
pub const MAX_LIMIT: u64 = 100;
/// dsh's snippet length, in code points (`index.ts:83`).
pub const SNIPPET_CHARS: u64 = 240;
/// dsh's read window (`session-query/src/config.ts:6`).
pub const READ_WINDOW_MAX: u64 = 50;
/// dsh's concurrent cold reads (`config.ts:9`).
pub const PERSISTED_READ_CONCURRENCY: u64 = 4;
/// dsh's cold-observation cache (`config.ts:12`).
pub const PREPARED_SESSION_CACHE_SIZE: u64 = 5;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
/// dsh's page bound, `Number.MAX_SAFE_INTEGER - 1` (`query.ts:24`).
const MAX_PAGE_LIMIT: u64 = MAX_SAFE_INTEGER - 1;

/// When the SQLite index opens; `Never` turns search off. (`OpenAt`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAt {
    Startup,
    FirstSearch,
    Never,
}

impl fmt::Display for OpenAt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Startup => "startup",
            Self::FirstSearch => "first-search",
            Self::Never => "never",
        })
    }
}

/// The checked config. (`ResolvedConfig`, `index.ts:121-131`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionQueryConfig {
    /// The derived index's path; `:memory:` for an ephemeral one.
    pub path: String,
    pub open_at: OpenAt,
    /// `wal`, `delete`, `truncate` or `persist`.
    pub journal_mode: String,
    pub default_limit: u64,
    pub max_limit: u64,
    pub snippet_chars: u64,
    pub read_window_max: u64,
    pub persisted_read_concurrency: u64,
    pub prepared_session_cache_size: u64,
}

impl Default for SessionQueryConfig {
    /// dsh's base bundle's row: an in-memory path, search off.
    fn default() -> Self {
        Self {
            path: ":memory:".into(),
            open_at: OpenAt::Never,
            journal_mode: "wal".into(),
            default_limit: DEFAULT_LIMIT,
            max_limit: MAX_LIMIT,
            snippet_chars: SNIPPET_CHARS,
            read_window_max: READ_WINDOW_MAX,
            persisted_read_concurrency: PERSISTED_READ_CONCURRENCY,
            prepared_session_cache_size: PREPARED_SESSION_CACHE_SIZE,
        }
    }
}

const KEYS: [&str; 9] = [
    "path",
    "openAt",
    "journalMode",
    "defaultLimit",
    "maxLimit",
    "snippetChars",
    "readWindowMax",
    "persistedReadConcurrency",
    "preparedSessionCacheSize",
];

/// A row's config, with dsh's defaults (`openAt` `startup` among them).
///
/// # Errors
///
/// An unknown key, or a value dsh refuses, in dsh's words: `session-search
/// SQLite config: …` (`SESSION_QUERY_INVALID_CONFIG`). And an `openAt`
/// other than `never`, which needs the SQLite index Karaka doesn't have yet.
pub fn resolve_config(config: &Value) -> Result<SessionQueryConfig, SessionQueryError> {
    let Value::Object(map) = config else {
        return Err(invalid("config must be an object"));
    };
    if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(invalid(&format!(
            "unknown key \"{key}\" (allowed: {})",
            KEYS.join(", ")
        )));
    }
    let path = match map.get("path") {
        Some(Value::String(path)) if !path.trim().is_empty() => path.clone(),
        _ => return Err(invalid("path must not be blank")),
    };
    let open_at = match map.get("openAt").map(Value::as_str) {
        None => OpenAt::Startup,
        Some(Some("startup")) => OpenAt::Startup,
        Some(Some("first-search")) => OpenAt::FirstSearch,
        Some(Some("never")) => OpenAt::Never,
        Some(_) => return Err(invalid("openAt is not supported")),
    };
    let page = |key: &str, default: u64| match whole(map, key) {
        None => Ok(default),
        Some(Some(value)) if (1..=MAX_PAGE_LIMIT).contains(&value) => Ok(value),
        Some(_) => Err(invalid(&format!(
            "{key} must be an integer between 1 and {MAX_PAGE_LIMIT}"
        ))),
    };
    let default_limit = page("defaultLimit", DEFAULT_LIMIT)?;
    let max_limit = page("maxLimit", MAX_LIMIT)?;
    let snippet_chars = match whole(map, "snippetChars") {
        None => SNIPPET_CHARS,
        Some(Some(value)) if value >= 1 => value,
        Some(_) => return Err(invalid("snippetChars must be a positive integer")),
    };
    let read_window_max = match whole(map, "readWindowMax") {
        None => READ_WINDOW_MAX,
        Some(Some(value)) => value,
        Some(None) => return Err(invalid("readWindowMax must be a non-negative integer")),
    };
    let positive = |key: &str, default: u64| match whole(map, key) {
        None => Ok(default),
        Some(Some(value)) if (1..=MAX_SAFE_INTEGER).contains(&value) => Ok(value),
        Some(_) => Err(invalid(&format!("{key} must be a positive safe integer"))),
    };
    let persisted_read_concurrency =
        positive("persistedReadConcurrency", PERSISTED_READ_CONCURRENCY)?;
    let prepared_session_cache_size =
        positive("preparedSessionCacheSize", PREPARED_SESSION_CACHE_SIZE)?;
    if default_limit > max_limit {
        return Err(invalid(
            "defaultLimit must be less than or equal to maxLimit",
        ));
    }
    let journal_mode = match map.get("journalMode").map(Value::as_str) {
        None => "wal".to_owned(),
        Some(Some(mode)) if JOURNAL_MODES.contains(&mode) => mode.to_owned(),
        Some(_) => return Err(invalid("journalMode is not supported")),
    };
    // Karaka's own check, after dsh's: there is no index to open.
    if open_at != OpenAt::Never {
        return Err(invalid(&format!(
            "openAt \"{open_at}\" needs the SQLite search index, which Karaka doesn't have yet; \
             set openAt to \"never\""
        )));
    }
    Ok(SessionQueryConfig {
        path,
        open_at,
        journal_mode,
        default_limit,
        max_limit,
        snippet_chars,
        read_window_max,
        persisted_read_concurrency,
        prepared_session_cache_size,
    })
}

const JOURNAL_MODES: [&str; 4] = ["wal", "delete", "truncate", "persist"];

/// `None` when `key` is absent; `Some(None)` when its value isn't a whole,
/// non-negative number.
fn whole(map: &Map<String, Value>, key: &str) -> Option<Option<u64>> {
    map.get(key).map(Value::as_u64)
}

fn invalid(detail: &str) -> SessionQueryError {
    SessionQueryError {
        message: format!("session-search SQLite config: {detail}"),
        code: "SESSION_QUERY_INVALID_CONFIG",
    }
}
