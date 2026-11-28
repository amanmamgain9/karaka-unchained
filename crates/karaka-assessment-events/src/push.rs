//! The save tool's push: taken out of its result before the agent reads
//! it, and sent to the player's browsers. (Play This Life: `index.mjs`,
//! its `tools/execute` listener and `takePush`.)

use std::sync::Arc;

use karaka_identity::KarakaIdentity;
use karaka_session::SessionStore;
use karaka_tools::{ExecuteFuture, ExecuteListener, ExecuteNext, ToolExecution};
use serde_json::Value;

use crate::{Log, Streams, parse_worker_identity};

/// The tool whose result carries a push. (`SAVE_TOOL`.)
pub const SAVE_TOOL: &str = "mcp__play_this_life__submit_occurrence_assessment";

/// The push of a result, as JSON text, and the result without it: the
/// receipt alone. `None` when no part of the result is a JSON object with
/// a truthy `push`. (The plugin: `takePush`.)
///
/// The plugin reads each text part of the MCP result. Karaka's result is
/// those parts joined with `\n`, so the whole text is read first, which is
/// the one part Play This Life's tool returns, then each line, since
/// `JSON.stringify` writes no newline.
pub fn take_push(text: &str) -> Option<(String, String)> {
    if let Some((push, receipt)) = split(text) {
        return Some((push, receipt));
    }
    if !text.contains('\n') {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    for (index, line) in lines.iter().enumerate() {
        if let Some((push, receipt)) = split(line) {
            let mut parts: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
            parts[index] = receipt;
            return Some((push, parts.join("\n")));
        }
    }
    None
}

/// One part: its push and its receipt.
fn split(text: &str) -> Option<(String, String)> {
    let Ok(Value::Object(mut body)) = serde_json::from_str::<Value>(text) else {
        return None;
    };
    let truthy = match body.get("push") {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    };
    if !truthy {
        return None;
    }
    let push = body.shift_remove("push")?;
    Some((push.to_string(), Value::Object(body).to_string()))
}

/// The `tools/execute` listener: after the save, its push goes to the
/// owner's player, and the agent gets the receipt alone.
pub(crate) struct SavePush {
    pub streams: Arc<Streams>,
    pub store: Arc<SessionStore>,
    pub identity: Arc<KarakaIdentity>,
    pub log: Log,
}

impl ExecuteListener for SavePush {
    fn around<'a>(&'a self, call: &'a ToolExecution, next: ExecuteNext<'a>) -> ExecuteFuture<'a> {
        Box::pin(async move {
            let mut result = next.run().await?;
            if call.name != SAVE_TOOL || result.is_error {
                return Ok(result);
            }
            // Stripped before anything can fail, so the agent never reads
            // the player's snapshot.
            let Some((push, receipt)) = take_push(&result.content) else {
                return Ok(result);
            };
            result.content = receipt;
            if let Err(error) = self.deliver(call, &push).await {
                (self.log)(&format!("Assessment push failed. {error}"));
            }
            Ok(result)
        })
    }
}

impl SavePush {
    async fn deliver(&self, call: &ToolExecution, push: &str) -> Result<(), String> {
        let Some(session) = call
            .agent
            .as_ref()
            .and_then(|agent| self.store.get(agent.id()))
        else {
            return Ok(());
        };
        let owner = self
            .identity
            .owner_of_session(&session)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(owner) = owner {
            let player = parse_worker_identity(owner.user_id.as_str(), "assessment")?.player_key;
            self.streams.send_to(&player, push);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::take_push;

    #[test]
    fn the_push_is_taken_out_and_the_receipt_kept_in_order() {
        let text =
            r#"{"occurrenceId":"o1","push":{"reward":3,"player":{"xp":10}},"savedAt":"09:00"}"#;
        let (push, receipt) = take_push(text).unwrap();
        assert_eq!(push, r#"{"reward":3,"player":{"xp":10}}"#);
        assert_eq!(receipt, r#"{"occurrenceId":"o1","savedAt":"09:00"}"#);
        // A later part of a joined result.
        let joined = format!("notice\n{text}");
        let (_, receipt) = take_push(&joined).unwrap();
        assert_eq!(
            receipt,
            "notice\n{\"occurrenceId\":\"o1\",\"savedAt\":\"09:00\"}"
        );
        // No push, a falsy one, or text that isn't a JSON object: nothing.
        for kept in [
            r#"{"occurrenceId":"o1"}"#,
            r#"{"push":null}"#,
            r#"{"push":false}"#,
            r#"{"push":""}"#,
            r#"{"push":0}"#,
            "[1,2]",
            "not json",
        ] {
            assert_eq!(take_push(kept), None, "{kept}");
        }
    }
}
