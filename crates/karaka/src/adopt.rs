//! `ask`'s session identity, as dsh's headless runner chooses it: a fresh
//! `session-<uuid>` for each run, or, with `--session-id`, the stored
//! session of that exact id, adopted only when the runner may drive it.
//! (dsh: `bundle/headless/src/index.ts`, `resolveAgent` and
//! `assertAdoptable`; README, "Choosing the session identity".)

use karaka_agent::Agents;
use karaka_agent_presets::AgentPresets;
use karaka_kernel::Runtime;
use karaka_session::{Entry, SessionEvent, SessionHeader, SessionId};
use karaka_session_persistence::{DurableSessions, PersistenceError, SessionAccess};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;

/// A fresh identity: `session-` and a random (version 4) UUID, as dsh's
/// `session-${randomUUID()}`.
pub fn fresh_id() -> Result<SessionId, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "couldn't generate a session id".to_owned())?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(SessionId::new(format!(
        "session-{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )))
}

/// The preset a session runs under now: its header's, advanced by each
/// `agent-preset/selected` event. A malformed selection is refused, so it
/// never reads as "no preset". (dsh: `currentPreset`.)
fn current_preset(
    header: &SessionHeader,
    events: &[Entry],
    id: &SessionId,
) -> Result<Option<String>, String> {
    let mut preset = header.agent_preset.clone();
    for entry in events {
        let SessionEvent::Passthrough(passthrough) = &entry.event else {
            continue;
        };
        if passthrough.event_type != karaka_agent_presets::SELECTED_EVENT {
            continue;
        }
        match passthrough.data.get("agentPreset") {
            Some(Value::String(selected)) if !selected.is_empty() => {
                preset = Some(selected.clone());
            }
            _ => {
                return Err(format!(
                    "session \"{id}\" records a malformed agent-preset/selected event and cannot be adopted"
                ));
            }
        }
    }
    Ok(preset)
}

/// Refuses a session `ask` must not drive: one under a preset this runtime
/// doesn't compose, a subagent's or a fork, one with no working directory,
/// or one recorded in another. (dsh: `assertAdoptable`.)
///
/// dsh's headless profile composes no presets, so it refuses any. Karaka's
/// `ask` composes those of `KARAKA_PRESETS`, so a preset the registry can
/// run is allowed.
pub fn assert_adoptable(
    runtime: &Runtime,
    header: &SessionHeader,
    events: &[Entry],
    id: &SessionId,
    cwd: Option<&str>,
) -> Result<(), String> {
    if let Some(preset) = current_preset(header, events, id)? {
        let composed = runtime.plugins().contains(&"agent-preset-registry")
            && runtime.get::<AgentPresets>().usable(Some(&preset)).is_ok();
        if !composed {
            return Err(format!(
                "session \"{id}\" runs under agent preset \"{preset}\", which the one-shot runner does not compose"
            ));
        }
    }
    if header.origin.is_some() || header.parent_session.is_some() {
        return Err(format!(
            "session \"{id}\" is a subagent or forked session and cannot be driven directly"
        ));
    }
    let Some(recorded) = &header.cwd else {
        return Err(format!(
            "session \"{id}\" recorded no working directory, so it cannot be adopted"
        ));
    };
    if Some(recorded.as_str()) != cwd {
        return Err(format!(
            "session \"{id}\" was recorded in \"{recorded}\", not \"{}\"",
            cwd.unwrap_or_default()
        ));
    }
    Ok(())
}

/// Checks the stored session `id` before `ask` takes it: storage, a live
/// agent, existence, then [`assert_adoptable`] on what is stored. The
/// caller then opens it, and checks again on what it opened. (dsh:
/// `resolveAgent`, up to the resume.)
///
/// dsh also requires its `sessionQuery` service, the way a later process
/// finds the session; here the persistence is read directly, so storage is
/// the one requirement.
pub async fn check_stored(
    runtime: &Runtime,
    durable: Option<&DurableSessions>,
    id: &SessionId,
    cwd: Option<&str>,
) -> Result<(), String> {
    let Some(durable) = durable else {
        return Err(
            "ask --session-id requires a session store (KARAKA_SESSIONS or a session-postgres row); the Session would not survive this process"
                .into(),
        );
    };
    if let Some(live) = runtime.get::<dyn Agents>().get(id)
        && let Some(session) = runtime.get::<karaka_session::SessionStore>().get(live.id())
    {
        assert_adoptable(runtime, session.header(), &session.events(), id, cwd)?;
        return Err(format!(
            "session \"{id}\" is live in this process, so the one-shot runner cannot own an exclusive run interval"
        ));
    }
    let handle = match durable.persistence().open(id, SessionAccess::Read).await {
        Ok(handle) => handle,
        Err(PersistenceError::NotFound(_)) => {
            return Err(format!(
                "session \"{id}\" does not exist; omit --session-id to start a new Session"
            ));
        }
        Err(error) => return Err(error.to_string()),
    };
    let header = handle.header().clone();
    let events = handle
        .read(0, None)
        .await
        .map_err(|error| error.to_string());
    let _ = handle.close().await;
    assert_adoptable(runtime, &header, &events?, id, cwd)
}

#[cfg(test)]
mod tests {
    use super::fresh_id;

    #[test]
    fn a_fresh_id_is_a_version_4_uuid() {
        let id = fresh_id().unwrap();
        let uuid = id.as_str().strip_prefix("session-").unwrap();
        let parts: Vec<&str> = uuid.split('-').collect();
        assert_eq!(
            parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('4'));
        assert!(matches!(&parts[3][..1], "8" | "9" | "a" | "b"));
        assert_ne!(fresh_id().unwrap(), id);
    }
}
