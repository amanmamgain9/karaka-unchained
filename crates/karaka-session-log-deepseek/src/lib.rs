//! dsh's incremental session-log upload
//! (`@deepseek-ai/dsh-session-log-deepseek`,
//! `packages/session/session-log-deepseek`): each official DeepSeek request
//! carries a `dsh_session_log` field with the session's canonical events
//! since the last delivery the provider accepted. An accepted delivery is
//! recorded in the session's own log, as a
//! `session-log-deepseek/delivery-accepted` watermark, so a restarted
//! process resends only what it can't be sure of, with no store of its own.
//!
//! - The field: `{ version: 1, sessionFormatVersion, session, afterSeq,
//!   throughSeq, events }`, the events every one from `afterSeq + 1`
//!   through `throughSeq`, each its v4 envelope with raw numbers
//!   (`types.ts:59-70`).
//! - A request carries the longest pending prefix whose field fits in
//!   `maxBytes`, 8 MiB unless set; later requests carry on from its
//!   acceptance. An event that can't fit holds the upload there, said once.
//! - Only requests that name a session in the store carry it.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use karaka_deepseek_llm_api_extensions::{
    DeepSeekLlmApiExtensions, ExtensionProvider, ExtensionRequest, PreparedExtension,
};
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_session::{
    Entry, Passthrough, SESSION_FORMAT_VERSION, Seq, Session, SessionEvent, SessionId, SessionStore,
};
use serde_json::{Map, Value, json};

/// The request field this plugin owns (`types.ts:72-76`).
pub const FIELD: &str = "dsh_session_log";

/// The watermark event's type (`types.ts:78-90`).
pub const DELIVERY_ACCEPTED: &str = "session-log-deepseek/delivery-accepted";

/// dsh's default upper bound for the field, 8 MiB (`index.ts:53`).
pub const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Where the plugin's warnings go: dsh's `ctx.logger.warn`.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The plugin's config. (`Config`, `index.ts:39-54`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLogConfig {
    /// Whether requests carry the field. On unless set.
    pub enabled: bool,
    /// The largest field one request carries, in UTF-8 bytes.
    pub max_bytes: u64,
}

impl Default for SessionLogConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// The config in a row's `config`: `enabled`, a boolean, and `maxBytes`, a
/// whole number of at least 1, as dsh's schema reads them.
///
/// # Errors
///
/// An unknown key, or a value of the wrong kind.
pub fn resolve_config(config: &Value) -> Result<SessionLogConfig, String> {
    let Value::Object(map) = config else {
        return Err("session-log-deepseek: config must be an object".into());
    };
    if let Some(key) = map
        .keys()
        .find(|key| !["enabled", "maxBytes"].contains(&key.as_str()))
    {
        return Err(format!(
            "session-log-deepseek: unknown key \"{key}\" (allowed: enabled, maxBytes)"
        ));
    }
    let mut resolved = SessionLogConfig::default();
    match map.get("enabled") {
        None => {}
        Some(Value::Bool(enabled)) => resolved.enabled = *enabled,
        Some(other) => {
            return Err(format!(
                "session-log-deepseek: enabled ({other}) must be a boolean"
            ));
        }
    }
    match map.get("maxBytes") {
        None => {}
        Some(value) => match value.as_u64().filter(|bytes| *bytes >= 1) {
            Some(bytes) => resolved.max_bytes = bytes,
            None => {
                return Err(format!(
                    "session-log-deepseek: maxBytes ({value}) must be a whole number of at least 1"
                ));
            }
        },
    }
    Ok(resolved)
}

/// The session header as raw JSON for the wire. (`wireHeader`,
/// `index.ts:66-79`.)
pub fn wire_header(session: &Session) -> Value {
    let header = session.header();
    let mut wire = Map::new();
    wire.insert("version".into(), json!(SESSION_FORMAT_VERSION));
    wire.insert("id".into(), json!(header.id.as_str()));
    wire.insert("createdAt".into(), json!(header.created_at));
    if let Some(cwd) = &header.cwd {
        wire.insert("cwd".into(), json!(cwd));
    }
    if let Some(parent) = &header.parent_session {
        wire.insert("parentSession".into(), json!(parent.as_str()));
    }
    if header.is_seeded {
        wire.insert("seedLength".into(), json!(session.inherited_event_count()));
    }
    if header.origin.is_some() {
        wire.insert("origin".into(), json!("subagent"));
    }
    wire.insert("delegationDepth".into(), json!(header.delegation_depth));
    if let Some(preset) = &header.agent_preset {
        wire.insert("agentPreset".into(), json!(preset));
    }
    Value::Object(wire)
}

/// One event's envelope for the wire, keys in dsh's order: `seq`, `time`,
/// `data`, `ignorable`, `type`, then a surface event's `surfaceOp` and
/// `sourceEventSeqs`. (`wireEvent`, `index.ts:82-116`.)
pub fn wire_event(entry: &Entry) -> Value {
    let Value::Object(stored) = serde_json::to_value(entry).expect("an entry is JSON") else {
        unreachable!("an entry is a JSON object")
    };
    let mut wire = Map::new();
    for key in [
        "seq",
        "time",
        "data",
        "ignorable",
        "type",
        "surfaceOp",
        "sourceEventSeqs",
    ] {
        if let Some(value) = stored.get(key) {
            wire.insert(key.into(), value.clone());
        }
    }
    Value::Object(wire)
}

/// A value's JSON text, in UTF-8 bytes. (`jsonBytes`, `index.ts:127-137`.)
fn json_bytes(value: &Value) -> u64 {
    serde_json::to_string(value).expect("a value is JSON").len() as u64
}

/// The highest seq a delivery of this session, in this format, was
/// accepted through; -1 before any. (`acceptedThrough`, `index.ts:143-178`.)
///
/// # Errors
///
/// A watermark that doesn't read, in dsh's words.
pub fn accepted_through(session: &Session) -> Result<i64, String> {
    let mut through: i64 = -1;
    for entry in session.events() {
        let SessionEvent::Passthrough(passthrough) = &entry.event else {
            continue;
        };
        if passthrough.event_type != DELIVERY_ACCEPTED {
            continue;
        }
        let data = &passthrough.data;
        let format = match data.get("sessionFormatVersion") {
            None => 0,
            Some(value) => value.as_u64().ok_or_else(|| {
                format!(
                    "session-log-deepseek: malformed acceptance format version at seq {}",
                    entry.seq
                )
            })?,
        };
        if format != SESSION_FORMAT_VERSION {
            continue;
        }
        let malformed = || {
            format!(
                "session-log-deepseek: malformed acceptance watermark at seq {}",
                entry.seq
            )
        };
        let accepted = data
            .get("throughSeq")
            .and_then(Value::as_u64)
            .ok_or_else(malformed)?;
        let session_id = data
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(malformed)?;
        if accepted >= entry.seq.0 {
            return Err(malformed());
        }
        if session_id != session.id().as_str() {
            continue;
        }
        through = through.max(accepted as i64);
    }
    Ok(through)
}

/// The `dsh_session_log` field's provider. (`apply`, `index.ts:184-247`.)
pub struct SessionLogProvider {
    config: SessionLogConfig,
    sessions: Arc<SessionStore>,
    log: Log,
    /// The event each session's upload was last held at, warned once.
    blocked: Mutex<HashMap<SessionId, Seq>>,
}

impl SessionLogProvider {
    pub fn new(config: SessionLogConfig, sessions: Arc<SessionStore>, log: Log) -> Self {
        Self {
            config,
            sessions,
            log,
            blocked: Mutex::new(HashMap::new()),
        }
    }
}

impl ExtensionProvider for SessionLogProvider {
    fn prepare(&self, request: &ExtensionRequest<'_>) -> Result<Option<PreparedExtension>, String> {
        if !self.config.enabled {
            return Ok(None);
        }
        let Some(id) = request.session_id else {
            return Ok(None);
        };
        let Some(session) = self.sessions.get(&SessionId::new(id)) else {
            return Ok(None);
        };
        let after = accepted_through(&session)?;
        let pending = session.events_since(Seq((after + 1) as u64));
        let mut envelope = Map::new();
        envelope.insert("version".into(), json!(1));
        envelope.insert("sessionFormatVersion".into(), json!(SESSION_FORMAT_VERSION));
        envelope.insert("session".into(), wire_header(&session));
        envelope.insert("afterSeq".into(), json!(after));
        // The field's bytes without events or throughSeq digits; each
        // candidate prefix adds its own.
        let mut empty = envelope.clone();
        empty.insert("throughSeq".into(), json!(0));
        empty.insert("events".into(), json!([]));
        let mut bytes = json_bytes(&Value::Object(empty)) - 1;
        let mut events: Vec<Value> = Vec::new();
        let mut candidate = 0;
        for entry in &pending {
            let wire = wire_event(entry);
            let next = bytes + u64::from(!events.is_empty()) + json_bytes(&wire);
            candidate = next + entry.seq.0.to_string().len() as u64;
            if candidate > self.config.max_bytes {
                break;
            }
            bytes = next;
            events.push(wire);
        }
        let Some(last) = events.len().checked_sub(1).map(|index| &pending[index]) else {
            if let Some(first) = pending.first() {
                let mut blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
                if blocked.get(session.id()) != Some(&first.seq) {
                    blocked.insert(session.id().clone(), first.seq);
                    (self.log)(&format!(
                        "session-log-deepseek: event {seq} of session \"{session}\" needs a {candidate}-byte dsh_session_log field, above maxBytes {max}; this session's upload stays at event {seq} until maxBytes admits it",
                        seq = first.seq,
                        session = session.id(),
                        max = self.config.max_bytes,
                    ));
                }
            }
            return Ok(None);
        };
        let through = last.seq;
        let mut value = envelope;
        value.insert("throughSeq".into(), json!(through.0));
        value.insert("events".into(), Value::Array(events));
        Ok(Some(PreparedExtension {
            value: Value::Object(value),
            accept: Some(Box::new(move || {
                let mut data = Map::new();
                data.insert("sessionId".into(), json!(session.id().as_str()));
                data.insert("sessionFormatVersion".into(), json!(SESSION_FORMAT_VERSION));
                data.insert("throughSeq".into(), json!(through.0));
                session
                    .append(SessionEvent::Passthrough(Passthrough {
                        event_type: DELIVERY_ACCEPTED.into(),
                        data: Value::Object(data),
                        surface_op: None,
                        source_event_seqs: None,
                    }))
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })),
        }))
    }
}

impl fmt::Debug for SessionLogProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLogProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Registers the `dsh_session_log` field. (dsh: the `session-log-deepseek`
/// row.)
#[derive(Default)]
pub struct SessionLogDeepSeekPlugin {
    config: SessionLogConfig,
    log: Option<Log>,
}

impl SessionLogDeepSeekPlugin {
    pub fn new(config: SessionLogConfig) -> Self {
        Self { config, log: None }
    }

    /// Sends the plugin's warnings to `log`; without it they go nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = Some(log);
        self
    }
}

impl fmt::Debug for SessionLogDeepSeekPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLogDeepSeekPlugin")
            .field("config", &self.config)
            .field("log", &self.log.is_some())
            .finish()
    }
}

impl Plugin for SessionLogDeepSeekPlugin {
    fn name(&self) -> &str {
        "session-log-deepseek"
    }

    fn requires(&self) -> Vec<PortId> {
        vec![
            PortId::of::<DeepSeekLlmApiExtensions>(),
            PortId::of::<SessionStore>(),
        ]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let log = self.log.clone().unwrap_or_else(|| Arc::new(|_| {}));
        let provider = SessionLogProvider::new(self.config, ctx.get::<SessionStore>(), log);
        ctx.get::<DeepSeekLlmApiExtensions>()
            .register(FIELD, Arc::new(provider))?;
        Ok(())
    }
}
