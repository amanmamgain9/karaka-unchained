//! The fixed-density heuristic every price comes from: four characters a
//! token, plus a block's and a role's framing. (dsh: `token-meter/src/
//! estimate.ts`.)
//!
//! A character is a UTF-16 code unit, as JavaScript's `length` counts it,
//! and a block that isn't text, reasoning or a tool call is priced by the
//! length of its JSON, as dsh prices `JSON.stringify(block)`. Blocks are
//! read as their v4 JSON for that reason.

use karaka_session::RequestHeader;
use serde_json::Value;

/// Characters a token. (`CHARS_PER_TOKEN`.)
pub const CHARS_PER_TOKEN: u64 = 4;

/// A block's JSON framing and type tag. (`BLOCK_OVERHEAD`.)
pub const BLOCK_OVERHEAD: u64 = 4;

/// A message's role field. (`ROLE_OVERHEAD`.)
pub const ROLE_OVERHEAD: u64 = 4;

/// JavaScript's `text.length`: UTF-16 code units.
pub fn js_length(text: &str) -> u64 {
    text.encode_utf16().count() as u64
}

/// `Math.ceil(characters / CHARS_PER_TOKEN)`.
fn tokens_of(characters: u64) -> u64 {
    characters.div_ceil(CHARS_PER_TOKEN)
}

fn text_of<'a>(block: &'a Value, key: &str) -> &'a str {
    block.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The structural price of a block outside the typed arms: its JSON. An
/// image's `offloaded` mark is left out, since its request price is the
/// route's. (`estimateStructuralBlock`.)
pub fn estimate_structural_block(block: &Value) -> u64 {
    let text = match block {
        Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("image") => {
            let mut reference = map.clone();
            reference.shift_remove("offloaded");
            Value::Object(reference).to_string()
        }
        other => other.to_string(),
    };
    BLOCK_OVERHEAD + tokens_of(js_length(&text))
}

/// Content blocks under the heuristic, with each block's overhead.
/// (`estimateContent`.)
pub fn estimate_content(blocks: &[Value]) -> u64 {
    blocks
        .iter()
        .map(|block| match block.get("type").and_then(Value::as_str) {
            Some("text" | "reasoning") => {
                tokens_of(js_length(text_of(block, "text"))) + BLOCK_OVERHEAD
            }
            Some("tool-call") => {
                tokens_of(js_length(text_of(block, "name")))
                    + tokens_of(js_length(text_of(block, "arguments")))
                    + BLOCK_OVERHEAD
            }
            _ => estimate_structural_block(block),
        })
        .sum()
}

/// The rendered system prompt: its text, with a role's framing and no
/// block overhead, since adapters send it as a plain string; 0 for empty
/// content. (`estimateSystemMessage`.)
pub fn estimate_system_message(content: &[Value]) -> u64 {
    if content.is_empty() {
        return 0;
    }
    let characters: u64 = content
        .iter()
        .map(|block| match block.get("type").and_then(Value::as_str) {
            Some("text") => js_length(text_of(block, "text")),
            _ => js_length(&block.to_string()),
        })
        .sum();
    tokens_of(characters) + ROLE_OVERHEAD
}

/// One message of `role` with `content`. (`estimateMessage`.)
pub fn estimate_message(role: &str, content: &[Value]) -> u64 {
    if role == "system" {
        return estimate_system_message(content);
    }
    estimate_content(content) + ROLE_OVERHEAD
}

/// A request envelope's tool schemas, its only priced field; 0 with none.
/// (`estimateToolsTokens`.)
pub fn estimate_tools_tokens(header: Option<&RequestHeader>) -> u64 {
    match header.and_then(|header| header.tools.as_ref()) {
        Some(tools) if !tools.is_empty() => {
            tokens_of(js_length(&Value::Array(tools.clone()).to_string())) + BLOCK_OVERHEAD
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn text_is_priced_by_utf16_units() {
        assert_eq!(
            estimate_content(&[json!({ "type": "text", "text": "" })]),
            4
        );
        assert_eq!(
            estimate_content(&[json!({ "type": "text", "text": "abcde" })]),
            6
        );
        // An astral character is two code units.
        assert_eq!(js_length("😀"), 2);
        assert_eq!(
            estimate_content(&[json!({ "type": "reasoning", "text": "😀😀😀" })]),
            6
        );
        assert_eq!(
            estimate_content(&[
                json!({ "type": "tool-call", "id": "c", "name": "read", "arguments": "{\"a\":1}" })
            ]),
            1 + 2 + 4
        );
        // Anything else by its JSON; an image's mark is left out.
        let image = json!({ "type": "image", "attachment": { "id": "a" }, "offloaded": true });
        let bare = json!({ "type": "image", "attachment": { "id": "a" } });
        assert_eq!(
            estimate_structural_block(&image),
            estimate_structural_block(&bare)
        );
        assert_eq!(
            estimate_structural_block(&bare),
            4 + (bare.to_string().len() as u64).div_ceil(4)
        );
    }

    #[test]
    fn a_system_prompt_has_no_block_overhead() {
        assert_eq!(estimate_message("system", &[]), 0);
        assert_eq!(
            estimate_message("system", &[json!({ "type": "text", "text": "abcdefgh" })]),
            2 + 4
        );
        assert_eq!(
            estimate_message("user", &[json!({ "type": "text", "text": "abcdefgh" })]),
            2 + 4 + 4
        );
    }
}
