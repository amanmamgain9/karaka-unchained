//! `session-query-sqlite`'s config, checked as dsh's `resolveConfig` checks
//! it (`session-query-sqlite/src/index.ts:1019-1063`).

use karaka_session_query::{OpenAt, SessionQueryConfig, resolve_config};
use serde_json::{Value, json};

fn refused(config: Value) -> String {
    let error = resolve_config(&config).unwrap_err();
    assert_eq!(error.code, "SESSION_QUERY_INVALID_CONFIG");
    error.message
}

#[test]
fn the_base_bundle_row_resolves_to_dsh_defaults() {
    let config = resolve_config(&json!({ "path": ":memory:", "openAt": "never" })).unwrap();
    assert_eq!(config, SessionQueryConfig::default());
    assert_eq!(config.open_at, OpenAt::Never);
    assert_eq!(config.journal_mode, "wal");
    assert_eq!(
        (
            config.default_limit,
            config.max_limit,
            config.snippet_chars,
            config.read_window_max,
            config.persisted_read_concurrency,
            config.prepared_session_cache_size,
        ),
        (20, 100, 240, 50, 4, 5)
    );
}

#[test]
fn every_key_is_kept() {
    let config = resolve_config(&json!({
        "path": "/tmp/index.sqlite",
        "openAt": "never",
        "journalMode": "delete",
        "defaultLimit": 5,
        "maxLimit": 5,
        "snippetChars": 1,
        "readWindowMax": 0,
        "persistedReadConcurrency": 2,
        "preparedSessionCacheSize": 3,
    }))
    .unwrap();
    assert_eq!(
        config,
        SessionQueryConfig {
            path: "/tmp/index.sqlite".into(),
            open_at: OpenAt::Never,
            journal_mode: "delete".into(),
            default_limit: 5,
            max_limit: 5,
            snippet_chars: 1,
            read_window_max: 0,
            persisted_read_concurrency: 2,
            prepared_session_cache_size: 3,
        }
    );
}

#[test]
fn values_dsh_refuses_are_refused_in_its_words() {
    let never = |extra: Value| {
        let mut config = json!({ "path": ":memory:", "openAt": "never" });
        config
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        config
    };
    let prefix = "session-search SQLite config: ";
    for (config, detail) in [
        (json!({}), "path must not be blank"),
        (json!({ "path": "  " }), "path must not be blank"),
        (
            json!({ "path": ":memory:", "openAt": "later" }),
            "openAt is not supported",
        ),
        (
            never(json!({ "defaultLimit": 0 })),
            "defaultLimit must be an integer between 1 and 9007199254740990",
        ),
        (
            never(json!({ "maxLimit": 1.5 })),
            "maxLimit must be an integer between 1 and 9007199254740990",
        ),
        (
            never(json!({ "snippetChars": 0 })),
            "snippetChars must be a positive integer",
        ),
        (
            never(json!({ "readWindowMax": -1 })),
            "readWindowMax must be a non-negative integer",
        ),
        (
            never(json!({ "persistedReadConcurrency": 0 })),
            "persistedReadConcurrency must be a positive safe integer",
        ),
        (
            never(json!({ "preparedSessionCacheSize": "5" })),
            "preparedSessionCacheSize must be a positive safe integer",
        ),
        (
            never(json!({ "defaultLimit": 101 })),
            "defaultLimit must be less than or equal to maxLimit",
        ),
        (
            never(json!({ "journalMode": "memory" })),
            "journalMode is not supported",
        ),
    ] {
        assert_eq!(refused(config), format!("{prefix}{detail}"));
    }
}

#[test]
fn unknown_keys_and_an_index_karaka_lacks_are_refused() {
    assert_eq!(
        refused(json!({ "path": ":memory:", "openAt": "never", "limit": 5 })),
        "session-search SQLite config: unknown key \"limit\" (allowed: path, openAt, journalMode, \
         defaultLimit, maxLimit, snippetChars, readWindowMax, persistedReadConcurrency, \
         preparedSessionCacheSize)"
    );
    // dsh's default `openAt` is `startup`, which opens the index.
    for config in [
        json!({ "path": ":memory:" }),
        json!({ "path": ":memory:", "openAt": "first-search" }),
    ] {
        let open_at = config["openAt"].as_str().unwrap_or("startup").to_owned();
        assert_eq!(
            refused(config),
            format!(
                "session-search SQLite config: openAt \"{open_at}\" needs the SQLite search \
                 index, which Karaka doesn't have yet; set openAt to \"never\""
            )
        );
    }
}
