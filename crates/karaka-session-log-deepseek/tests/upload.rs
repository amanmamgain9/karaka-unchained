//! The session-log upload, from dsh's `session-log-deepseek/tests/
//! upload.spec.ts` and `config.spec.ts`.
//!
//! Not ported, each for a reason: the type-level wire cases (`:55`,
//! `:65`); the cached-scan cases (`:276`, `:325`), since the watermarks are
//! folded afresh each request; the V3 migration (`:234`), which Karaka's
//! stores don't do; the plugin reload (`:570`) and volatile config
//! (`feedback-composition.spec.ts:181`), since plugins never unload or
//! reconfigure; the feedback events (`feedback-composition.spec.ts:81`),
//! which Karaka doesn't log; and the string-limit case (`:697`), since a
//! `serde_json::Value` always serializes.

use std::sync::{Arc, Mutex};

use karaka_deepseek_llm_api_extensions::{
    DeepSeekLlmApiExtensions, DeepSeekLlmApiExtensionsPlugin, ExtensionProvider, ExtensionRequest,
};
use karaka_kernel::Runtime;
use karaka_session::{
    Entry, Origin, Seq, Session, SessionHeader, SessionId, SessionStore, SessionsPlugin,
};
use karaka_session_log_deepseek::{
    DEFAULT_MAX_BYTES, DELIVERY_ACCEPTED, FIELD, SessionLogConfig, SessionLogDeepSeekPlugin,
    SessionLogProvider, accepted_through, resolve_config, wire_event, wire_header,
};
use serde_json::{Value, json};

struct Upload {
    sessions: Arc<SessionStore>,
    provider: SessionLogProvider,
    warnings: Arc<Mutex<Vec<String>>>,
}

fn upload(config: SessionLogConfig) -> Upload {
    let sessions = Arc::new(SessionStore::new());
    let warnings: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&warnings);
    let provider = SessionLogProvider::new(
        config,
        Arc::clone(&sessions),
        Arc::new(move |line: &str| heard.lock().unwrap().push(line.into())),
    );
    Upload {
        sessions,
        provider,
        warnings,
    }
}

fn push(
    session: &Session,
    kind: &str,
    data: Value,
    surface: Option<Value>,
    sources: Option<Value>,
) -> Seq {
    let mut event =
        json!({ "type": kind, "seq": session.len(), "time": session.len() + 1, "data": data });
    if let Some(surface) = surface {
        event["surfaceOp"] = surface;
    }
    if let Some(sources) = sources {
        event["sourceEventSeqs"] = sources;
    }
    let entry: Entry = serde_json::from_value(event).unwrap();
    session.append(entry.event).unwrap()
}

fn user(session: &Session, text: &str) -> Seq {
    push(
        session,
        "user/message",
        json!({ "id": format!("u-{}", session.len()), "role": "user",
                "content": [{ "type": "text", "text": text }], "source": { "kind": "user" } }),
        Some(json!("append")),
        None,
    )
}

/// One prepared field, committed when `accept`.
fn field(upload: &Upload, session: &Session, accept: bool) -> Option<Value> {
    let body = json!({});
    let prepared = upload
        .provider
        .prepare(&ExtensionRequest {
            body: &body,
            session_id: Some(session.id().as_str()),
            purpose: None,
        })
        .unwrap()?;
    if accept {
        (prepared.accept.unwrap())().unwrap();
    }
    Some(prepared.value)
}

fn seqs(value: &Value) -> Vec<u64> {
    value["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["seq"].as_u64().unwrap())
        .collect()
}

/// dsh: "does not contribute the session log when explicitly disabled"
/// (`:165`).
#[test]
fn a_disabled_upload_sends_nothing() {
    let upload = upload(SessionLogConfig {
        enabled: false,
        ..SessionLogConfig::default()
    });
    let session = upload.sessions.create(SessionId::new("off")).unwrap();
    user(&session, "hi");
    assert_eq!(field(&upload, &session, false), None);
}

/// dsh: "uploads the full first prefix, records acceptance, then sends
/// only the appended suffix" (`:180`).
#[test]
fn the_first_request_sends_everything_and_the_next_only_what_followed() {
    let upload = upload(SessionLogConfig::default());
    let session = upload
        .sessions
        .create(SessionId::new("incremental"))
        .unwrap();
    user(&session, "one");
    user(&session, "two");
    let first = field(&upload, &session, true).unwrap();
    assert_eq!(first["afterSeq"], -1);
    assert_eq!(first["throughSeq"], 1);
    assert_eq!(seqs(&first), [0, 1]);
    // The watermark, in the log itself.
    let events = session.events();
    let watermark = serde_json::to_value(events.last().unwrap()).unwrap();
    assert_eq!(watermark["type"], DELIVERY_ACCEPTED);
    assert_eq!(
        watermark["data"],
        json!({ "sessionId": "incremental", "sessionFormatVersion": 4, "throughSeq": 1 })
    );
    user(&session, "three");
    let second = field(&upload, &session, false).unwrap();
    assert_eq!(second["afterSeq"], 1);
    // The watermark itself is part of the next delivery.
    assert_eq!(seqs(&second), [2, 3]);
    assert_eq!(second["events"][0]["type"], DELIVERY_ACCEPTED);
    // Unaccepted, the same suffix goes again.
    let again = field(&upload, &session, false).unwrap();
    assert_eq!(seqs(&again), [2, 3]);
}

/// dsh: "reconstructs a persisted cursor and ignores an inherited parent
/// watermark in a fork" (`:211`), "ignores another format generation"
/// (`:337`) and "takes the maximum watermark when concurrent acceptances
/// settle out of order" (`:264`).
#[test]
fn only_this_sessions_watermarks_in_this_format_count() {
    let store = SessionStore::new();
    let session = store.create(SessionId::new("child")).unwrap();
    for _ in 0..4 {
        user(&session, "x");
    }
    let watermark = |id: &str, format: Value, through: u64| {
        let mut data = json!({ "sessionId": id, "throughSeq": through });
        if !format.is_null() {
            data["sessionFormatVersion"] = format;
        }
        push(&session, DELIVERY_ACCEPTED, data, None, None);
    };
    watermark("parent", json!(4), 3);
    assert_eq!(accepted_through(&session), Ok(-1));
    watermark("child", json!(3), 3);
    watermark("child", Value::Null, 3);
    assert_eq!(accepted_through(&session), Ok(-1));
    watermark("child", json!(4), 2);
    watermark("child", json!(4), 1);
    assert_eq!(accepted_through(&session), Ok(2));
}

/// dsh: "fails closed on a malformed persisted acceptance watermark"
/// (`:533`) and "rejects a negative persisted acceptance watermark"
/// (`:548`).
#[test]
fn a_malformed_watermark_fails_the_field_closed() {
    for data in [
        json!({ "sessionId": "s", "sessionFormatVersion": 4, "throughSeq": -1 }),
        json!({ "sessionId": "s", "sessionFormatVersion": 4, "throughSeq": "1" }),
        json!({ "sessionId": "", "sessionFormatVersion": 4, "throughSeq": 0 }),
        json!({ "sessionId": "s", "sessionFormatVersion": 4, "throughSeq": 99 }),
    ] {
        let upload = upload(SessionLogConfig::default());
        let session = upload.sessions.create(SessionId::new("s")).unwrap();
        user(&session, "x");
        let seq = push(&session, DELIVERY_ACCEPTED, data.clone(), None, None);
        let message = format!("session-log-deepseek: malformed acceptance watermark at seq {seq}");
        assert_eq!(accepted_through(&session), Err(message.clone()), "{data}");
        let body = json!({});
        assert_eq!(
            upload
                .provider
                .prepare(&ExtensionRequest {
                    body: &body,
                    session_id: Some("s"),
                    purpose: None,
                })
                .unwrap_err(),
            message
        );
    }
    let store = SessionStore::new();
    let session = store.create(SessionId::new("s")).unwrap();
    push(
        &session,
        DELIVERY_ACCEPTED,
        json!({ "sessionId": "s", "sessionFormatVersion": -1, "throughSeq": 0 }),
        None,
        None,
    );
    assert_eq!(
        accepted_through(&session),
        Err("session-log-deepseek: malformed acceptance format version at seq 0".into())
    );
}

/// dsh: "omits the field for direct or stale requests and uploads the
/// prior acceptance marker next" (`:387`).
#[test]
fn a_request_with_no_known_session_carries_nothing() {
    let upload = upload(SessionLogConfig::default());
    let body = json!({});
    for session_id in [None, Some("missing")] {
        assert!(
            upload
                .provider
                .prepare(&ExtensionRequest {
                    body: &body,
                    session_id,
                    purpose: None,
                })
                .unwrap()
                .is_none()
        );
    }
}

/// dsh: "translates logical brands and isSeeded into the raw upload DTO"
/// (`:413`).
#[test]
fn the_header_goes_out_as_dsh_writes_it() {
    let store = SessionStore::new();
    let mut header = SessionHeader::new(SessionId::new("fork"), 7);
    header.cwd = Some("/work".into());
    header.parent_session = Some(SessionId::new("parent"));
    header.is_seeded = true;
    header.origin = Some(Origin::Subagent);
    header.delegation_depth = 2;
    header.agent_preset = Some("minimal".into());
    let session = store.restore_with(header, 0, Vec::new()).unwrap();
    assert_eq!(
        wire_header(&session).to_string(),
        r#"{"version":4,"id":"fork","createdAt":7,"cwd":"/work","parentSession":"parent","seedLength":0,"origin":"subagent","delegationDepth":2,"agentPreset":"minimal"}"#
    );
    let plain = store.create(SessionId::new("plain")).unwrap();
    let wire = wire_header(&plain);
    assert_eq!(wire["delegationDepth"], 0);
    assert!(wire.get("seedLength").is_none() && wire.get("cwd").is_none());
}

/// dsh: "translates ignorable and surface event envelopes to raw wire
/// values" (`:484`), "uploads system append and replacement placement"
/// (`:125`) and "uploads Assistant provider metadata only through its
/// embedded stream" (`:102`).
#[test]
fn each_event_keeps_its_envelope_in_dshs_key_order() {
    let store = SessionStore::new();
    let session = store.create(SessionId::new("wire")).unwrap();
    push(&session, "turn/start", json!({ "turn": 1 }), None, None);
    let prompt = push(
        &session,
        "system/message",
        json!({ "turn": 1, "step": 1, "message": { "id": "s", "role": "system",
                "content": [{ "type": "text", "text": "old" }], "source": { "kind": "system-prompt" } } }),
        Some(json!("append")),
        None,
    );
    push(
        &session,
        "system/message",
        json!({ "turn": 1, "step": 1, "message": { "id": "s2", "role": "system",
                "content": [{ "type": "text", "text": "new" }], "source": { "kind": "system-prompt" } } }),
        Some(json!({ "op": "replace", "startSeq": prompt.0, "endSeq": prompt.0 })),
        Some(json!([prompt.0])),
    );
    push(&session, "custom/thing", json!({ "x": 1 }), None, None);
    let events = session.events();
    let wire: Vec<String> = events
        .iter()
        .map(|entry| wire_event(entry).to_string())
        .collect();
    // Every envelope opens with its seq and time, as dsh's does.
    for (index, text) in wire.iter().enumerate() {
        assert!(
            text.starts_with(&format!(r#"{{"seq":{index},"time":"#)),
            "{text}"
        );
    }
    assert!(
        wire[0].ends_with(r#""data":{"turn":1},"type":"turn/start"}"#),
        "{}",
        wire[0]
    );
    assert!(
        wire[1].ends_with(r#""type":"system/message","surfaceOp":"append"}"#),
        "{}",
        wire[1]
    );
    assert!(
        wire[2].ends_with(r#""type":"system/message","surfaceOp":{"op":"replace","startSeq":1,"endSeq":1},"sourceEventSeqs":[1]}"#),
        "{}",
        wire[2]
    );
    assert!(
        wire[3].ends_with(r#""data":{"x":1},"type":"custom/thing"}"#),
        "{}",
        wire[3]
    );
}

/// dsh: "fills a request up to exactly maxBytes and leaves the next event
/// for a later request" (`:637`), "measures maxBytes in UTF-8 bytes"
/// (`:646`) and "drains a backlog larger than maxBytes through
/// consecutive accepted requests" (`:654`).
#[test]
fn a_request_carries_the_longest_prefix_that_fits() {
    // The field with two events, measured, is the limit.
    let measure = upload(SessionLogConfig::default());
    let probe = measure.sessions.create(SessionId::new("bounded")).unwrap();
    for text in ["é", "é", "é"] {
        user(&probe, text);
    }
    let body = json!({});
    let two = {
        let value = measure
            .provider
            .prepare(&ExtensionRequest {
                body: &body,
                session_id: Some("bounded"),
                purpose: None,
            })
            .unwrap()
            .unwrap()
            .value;
        let mut events = value["events"].as_array().unwrap().clone();
        events.truncate(2);
        let mut value = value;
        value["events"] = Value::Array(events);
        value["throughSeq"] = json!(1);
        value.to_string().len() as u64
    };
    let bounded = upload(SessionLogConfig {
        enabled: true,
        max_bytes: two,
    });
    let session = bounded.sessions.create(SessionId::new("bounded")).unwrap();
    for text in ["é", "é", "é"] {
        user(&session, text);
    }
    let first = field(&bounded, &session, true).unwrap();
    assert_eq!(seqs(&first), [0, 1]);
    assert_eq!(first.to_string().len() as u64, two);
    // The rest drains next: the third event and the watermark.
    let second = field(&bounded, &session, true).unwrap();
    assert_eq!(seqs(&second), [2, 3]);
}

/// dsh: "omits the field and keeps the watermark while the next pending
/// event alone exceeds maxBytes" (`:679`).
#[test]
fn an_event_too_big_for_any_request_holds_the_upload_and_is_said_once() {
    let upload = upload(SessionLogConfig {
        enabled: true,
        max_bytes: 300,
    });
    let session = upload.sessions.create(SessionId::new("held")).unwrap();
    user(&session, &"x".repeat(1_000));
    assert_eq!(field(&upload, &session, false), None);
    assert_eq!(field(&upload, &session, false), None);
    let warnings = upload.warnings.lock().unwrap().clone();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].starts_with("session-log-deepseek: event 0 of session \"held\" needs a "),
        "{warnings:?}"
    );
    assert!(warnings[0].ends_with(
        "-byte dsh_session_log field, above maxBytes 300; this session's upload stays at event 0 until maxBytes admits it"
    ));
}

/// dsh: "defaults each request to 8 MiB and accepts only positive integer
/// limits" (`config.spec.ts:34`).
#[test]
fn the_config_reads_as_dshs_schema_does() {
    assert_eq!(resolve_config(&json!({})), Ok(SessionLogConfig::default()));
    assert_eq!(SessionLogConfig::default().max_bytes, DEFAULT_MAX_BYTES);
    assert_eq!(DEFAULT_MAX_BYTES, 8 * 1024 * 1024);
    assert_eq!(
        resolve_config(&json!({ "enabled": false, "maxBytes": 10 })),
        Ok(SessionLogConfig {
            enabled: false,
            max_bytes: 10,
        })
    );
    for (config, message) in [
        (
            json!({ "maxBytes": 0 }),
            "session-log-deepseek: maxBytes (0) must be a whole number of at least 1",
        ),
        (
            json!({ "maxBytes": 1.5 }),
            "session-log-deepseek: maxBytes (1.5) must be a whole number of at least 1",
        ),
        (
            json!({ "enabled": "yes" }),
            "session-log-deepseek: enabled (\"yes\") must be a boolean",
        ),
        (
            json!({ "limit": 1 }),
            "session-log-deepseek: unknown key \"limit\" (allowed: enabled, maxBytes)",
        ),
    ] {
        assert_eq!(resolve_config(&config).unwrap_err(), message, "{config}");
    }
}

/// The plugin registers the field in the registry.
#[tokio::test]
async fn the_plugin_registers_dsh_session_log() {
    let runtime = Runtime::start(vec![
        Box::new(SessionLogDeepSeekPlugin::new(SessionLogConfig::default())),
        Box::new(DeepSeekLlmApiExtensionsPlugin::new()),
        Box::new(SessionsPlugin),
    ])
    .await
    .expect("the runtime starts");
    let registry = runtime.get::<DeepSeekLlmApiExtensions>();
    let session = runtime
        .get::<SessionStore>()
        .create(SessionId::new("registered"))
        .unwrap();
    user(&session, "hi");
    let body = json!({ "model": "m" });
    let prepared = registry.prepare(&ExtensionRequest {
        body: &body,
        session_id: Some("registered"),
        purpose: None,
    });
    assert_eq!(prepared.fields.len(), 1);
    assert_eq!(prepared.fields[0].0, FIELD);
    assert!(prepared.accept().is_ok());
    assert_eq!(accepted_through(&session), Ok(0));
}
