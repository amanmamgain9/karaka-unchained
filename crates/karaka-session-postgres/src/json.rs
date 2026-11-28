//! Headers and events as the `json` columns hold them.
//!
//! The columns are `json`, not `jsonb`: Postgres keeps a `json` value's
//! text exactly as written, where `jsonb` refuses `\u0000` and rewrites
//! keys and numbers. The plugin writes its parameters with type OID 114
//! (`json`) for that; here [`JsonText`] writes the text as a `json`
//! parameter and [`RawJson`] reads a column's text back, and serde_json,
//! with `preserve_order`, keeps the keys in the order they were written.
//!
//! The plugin writes `JSON.stringify` of Node's in-memory header and
//! event, so what is written here follows the key order Node builds them
//! in (`SessionStore.prepare` and `Session.append` in
//! `core/session/src/index.ts`).

use std::error::Error;

use bytes::BytesMut;
use karaka_session::{Entry, Origin, SESSION_FORMAT_VERSION, SessionHeader, SessionId};
use karaka_session_persistence::MAX_SAFE_INTEGER;
use serde_json::{Map, Value};
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

/// A `json` parameter: its text, sent as type `json`. (The plugin:
/// `sql.typed(value, 114)`.)
#[derive(Debug)]
pub(crate) struct JsonText<'a>(pub &'a str);

impl ToSql for JsonText<'_> {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        // A `json` value's binary form is its text.
        out.extend_from_slice(self.0.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::JSON
    }

    to_sql_checked!();
}

/// A `json` column's text, as stored.
pub(crate) struct RawJson(pub String);

impl<'a> FromSql<'a> for RawJson {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self(std::str::from_utf8(raw)?.to_owned()))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::JSON
    }
}

/// `header` as Node builds it: `version`, `id`, `createdAt`, then the
/// optional keys in their places. `delegationDepth` is left out at 0, as
/// Node leaves it out of a session nobody delegated.
pub(crate) fn header_json(header: &SessionHeader) -> Value {
    let mut map = Map::new();
    map.insert("version".into(), SESSION_FORMAT_VERSION.into());
    map.insert("id".into(), header.id.as_str().into());
    map.insert("createdAt".into(), header.created_at.into());
    if let Some(cwd) = &header.cwd {
        map.insert("cwd".into(), cwd.as_str().into());
    }
    if let Some(parent) = &header.parent_session {
        map.insert("parentSession".into(), parent.as_str().into());
    }
    map.insert("isSeeded".into(), header.is_seeded.into());
    if header.origin.is_some() {
        map.insert("origin".into(), "subagent".into());
    }
    if header.delegation_depth != 0 {
        map.insert("delegationDepth".into(), header.delegation_depth.into());
    }
    if let Some(preset) = &header.agent_preset {
        map.insert("agentPreset".into(), preset.as_str().into());
    }
    Value::Object(map)
}

/// Reads a stored header of session `id`, as dsh's session checks one it
/// restores, with its messages. (dsh: `validateSessionHeader` in
/// `core/session/src/index.ts`.)
///
/// Its `version` and `id` are checked before this. Keys dsh doesn't know
/// are allowed, as dsh allows them; the handle keeps the stored header
/// whole beside this, so they stay in the row.
pub(crate) fn header_of(id: &SessionId, value: &Value) -> Result<SessionHeader, String> {
    let Some(record) = value.as_object() else {
        return Err("session header is not a plain JSON record".into());
    };
    if record.contains_key("seedLength") {
        return Err("session header has invalid field \"seedLength\"".into());
    }
    if record.get("id").and_then(Value::as_str) != Some(id.as_str()) {
        return Err(format!(
            "session header id \"{}\" does not match session id \"{id}\"",
            display(record.get("id"))
        ));
    }
    let count = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_u64)
            .filter(|count| *count <= MAX_SAFE_INTEGER)
    };
    let created_at =
        count("createdAt").ok_or("session header createdAt must be a non-negative safe integer")?;
    let string = |key: &str, message: &str| match record.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(message.to_owned()),
    };
    let cwd = string("cwd", "session header cwd must be a string")?;
    if let Some(cwd) = &cwd
        && !std::path::Path::new(cwd).is_absolute()
    {
        return Err(format!(
            "session header cwd must be an absolute path, got \"{cwd}\""
        ));
    }
    let parent_session = string(
        "parentSession",
        "session header parentSession must be a string",
    )?;
    let Some(is_seeded) = record.get("isSeeded").and_then(Value::as_bool) else {
        return Err("session header isSeeded must be a boolean".into());
    };
    let origin = match record.get("origin") {
        None => None,
        Some(origin) if origin == "subagent" => Some(Origin::Subagent),
        Some(_) => return Err("session header origin must be \"subagent\"".into()),
    };
    let delegation_depth = match record.get("delegationDepth") {
        None => 0,
        Some(_) => count("delegationDepth")
            .ok_or("session header delegationDepth must be a non-negative safe integer")?,
    };
    let agent_preset = string("agentPreset", "session header agentPreset must be a string")?;
    Ok(SessionHeader {
        id: id.clone(),
        created_at,
        cwd,
        parent_session: parent_session.map(SessionId::new),
        is_seeded,
        origin,
        delegation_depth,
        agent_preset,
    })
}

/// A value as JavaScript's `String` shows it, for messages.
fn display(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// The envelope's keys in the order Node's `Session.append` builds an
/// event; `ignorable` last, as a plugin record has it.
const EVENT_ORDER: [&str; 7] = [
    "type",
    "seq",
    "time",
    "data",
    "sourceEventSeqs",
    "surfaceOp",
    "ignorable",
];

/// `entry` as a row: the v4 envelope with Node's key order.
pub(crate) fn event_json(entry: &Entry) -> Result<Value, serde_json::Error> {
    let Value::Object(mut envelope) = serde_json::to_value(entry)? else {
        unreachable!("an entry serializes to an object");
    };
    let mut ordered = Map::new();
    for key in EVENT_ORDER {
        if let Some(value) = envelope.shift_remove(key) {
            ordered.insert(key.into(), value);
        }
    }
    ordered.extend(envelope);
    Ok(Value::Object(ordered))
}

#[cfg(test)]
mod tests {
    use karaka_session::{Seq, SessionEvent, Time, UserMessage, UserSource};
    use serde_json::json;

    use super::*;

    #[test]
    fn a_header_is_written_in_nodes_order() {
        let mut header = SessionHeader::new(SessionId::new("s"), 5).with_cwd("/w");
        assert_eq!(
            header_json(&header).to_string(),
            r#"{"version":4,"id":"s","createdAt":5,"cwd":"/w","isSeeded":false}"#
        );
        header.parent_session = Some(SessionId::new("p"));
        header.is_seeded = true;
        header.origin = Some(Origin::Subagent);
        header.delegation_depth = 2;
        header.agent_preset = Some("coach".into());
        let written = header_json(&header);
        assert_eq!(
            written.to_string(),
            r#"{"version":4,"id":"s","createdAt":5,"cwd":"/w","parentSession":"p","isSeeded":true,"origin":"subagent","delegationDepth":2,"agentPreset":"coach"}"#
        );
        assert_eq!(header_of(&SessionId::new("s"), &written).unwrap(), header);
    }

    #[test]
    fn a_stored_header_is_checked_as_dsh_checks_it() {
        let id = SessionId::new("s");
        let refused = |value: Value| header_of(&id, &value).unwrap_err();
        assert_eq!(
            refused(json!([])),
            "session header is not a plain JSON record"
        );
        assert_eq!(
            refused(json!({ "version": 4, "id": "t", "createdAt": 1, "isSeeded": false })),
            "session header id \"t\" does not match session id \"s\""
        );
        assert_eq!(
            refused(json!({ "version": 4, "id": "s", "createdAt": -1, "isSeeded": false })),
            "session header createdAt must be a non-negative safe integer"
        );
        assert_eq!(
            refused(
                json!({ "version": 4, "id": "s", "createdAt": 1, "cwd": "w", "isSeeded": false })
            ),
            "session header cwd must be an absolute path, got \"w\""
        );
        assert_eq!(
            refused(json!({ "version": 4, "id": "s", "createdAt": 1 })),
            "session header isSeeded must be a boolean"
        );
        // A key dsh doesn't know is allowed.
        let header = header_of(
            &id,
            &json!({ "version": 4, "id": "s", "createdAt": 1, "isSeeded": false, "later": 1 }),
        )
        .unwrap();
        assert_eq!(header, SessionHeader::new(id, 1));
    }

    #[test]
    fn what_node_writes_that_reads_differently_here() {
        // Keys and numbers are read as written...
        let row: Value = serde_json::from_str(r#"{"b":1e+21,"a":0.1}"#).unwrap();
        let keys: Vec<&String> = row.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["b", "a"]);
        assert_eq!(row.to_string(), r#"{"b":1e+21,"a":0.1}"#);
        // A float is written in Rust's shortest form, which isn't always
        // JavaScript's: `JSON.stringify` writes these 1, 0, 1.5e-7,
        // 123456789012345680000 and 1e+300. Node reads either the same.
        let floats: Vec<String> = [1.0, -0.0, 1.5e-7, 1.2345678901234568e20, 1e300]
            .iter()
            .map(|f| serde_json::to_string(f).unwrap())
            .collect();
        assert_eq!(
            floats,
            ["1.0", "-0.0", "1.5e-7", "1.2345678901234568e+20", "1e+300"]
        );
        // A lone surrogate, which `JSON.stringify` escapes, isn't a Rust
        // string, so such a row doesn't read.
        assert!(serde_json::from_str::<Value>(r#""\ud800""#).is_err());
    }

    #[test]
    fn an_event_is_written_in_nodes_order() {
        let entry = Entry {
            seq: Seq(0),
            time: Time(7),
            ignorable: false,
            event: SessionEvent::user(UserMessage::text("u", UserSource::user(), "hi\u{0}")),
        };
        let row = event_json(&entry).unwrap();
        let keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(&keys[..4], ["type", "seq", "time", "data"]);
        assert_eq!(keys.last(), Some(&"surfaceOp"));
        // A zero byte is escaped, as `JSON.stringify` escapes it.
        assert!(row.to_string().contains(r"hi\u0000"));
        assert_eq!(serde_json::from_value::<Entry>(row).unwrap(), entry);
    }
}
