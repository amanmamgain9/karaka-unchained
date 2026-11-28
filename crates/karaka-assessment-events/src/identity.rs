//! A worker's identity, as Play This Life's app mints and reads it.
//! (Play This Life: `parseWorkerIdentity` in
//! `server/agents/access/credentials.ts`, lines 50-58.)
//!
//! A background worker's user id is `<role>:<base64url player key>:<run
//! token>`. The key must decode and encode back to the same text, so a
//! non-canonical encoding or one that isn't UTF-8 is refused.

/// The player key and run token of a worker's user id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerIdentity {
    pub player_key: String,
    pub run_token: String,
}

/// Reads `user_id` as a `role` worker's identity. (Play This Life:
/// `parseWorkerIdentity`, its regex
/// `/^(assessment|memory):([A-Za-z0-9_-]+):([0-9a-f-]{36})$/`.)
///
/// # Errors
///
/// `A <role> attempt identity is required.` when it doesn't match or is
/// another role's; `Invalid <role> attempt identity.` when the key is
/// empty or doesn't encode back to itself.
pub fn parse_worker_identity(user_id: &str, role: &str) -> Result<WorkerIdentity, String> {
    let required = || format!("A {role} attempt identity is required.");
    let mut parts = user_id.splitn(3, ':');
    let (Some(kind), Some(key), Some(token)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(required());
    };
    let matches = matches!(kind, "assessment" | "memory")
        && !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && token.len() == 36
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-');
    if !matches || kind != role {
        return Err(required());
    }
    let player_key = String::from_utf8_lossy(&decode_base64url(key)).into_owned();
    if player_key.is_empty() || karaka_browser_auth::encode_url(player_key.as_bytes()) != key {
        return Err(format!("Invalid {role} attempt identity."));
    }
    Ok(WorkerIdentity {
        player_key,
        run_token: token.to_owned(),
    })
}

/// Node's `Buffer.from(text, "base64url")` for text already in the
/// alphabet: each four characters are three bytes, and a last group of two
/// or three is one or two; a lone last character is dropped.
fn decode_base64url(text: &str) -> Vec<u8> {
    let value = |b: u8| -> u32 {
        match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a') + 26,
            b'0'..=b'9' => u32::from(b - b'0') + 52,
            b'-' => 62,
            _ => 63,
        }
    };
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    for group in text.as_bytes().chunks(4) {
        let mut bits = 0u32;
        for (index, b) in group.iter().enumerate() {
            bits |= value(*b) << (18 - 6 * index);
        }
        let take = match group.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => 0,
        };
        bytes.extend_from_slice(&bits.to_be_bytes()[1..1 + take]);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123abcd-0123-4567-89ab-0123456789ab";

    fn id(role: &str, key: &str) -> String {
        format!(
            "{role}:{}:{TOKEN}",
            karaka_browser_auth::encode_url(key.as_bytes())
        )
    }

    #[test]
    fn a_workers_identity_round_trips() {
        let parsed = parse_worker_identity(&id("assessment", "player-42"), "assessment").unwrap();
        assert_eq!(parsed.player_key, "player-42");
        assert_eq!(parsed.run_token, TOKEN);
        // Any UTF-8 key, at any length mod 3.
        for key in ["a", "ab", "abc", "ünïcødé ✓", "user@example.com"] {
            let parsed = parse_worker_identity(&id("memory", key), "memory").unwrap();
            assert_eq!(parsed.player_key, key);
        }
    }

    #[test]
    fn a_wrong_shape_or_role_is_required_and_a_bad_key_invalid() {
        let required = "A assessment attempt identity is required.";
        for bad in [
            "user-1".to_owned(),
            id("memory", "p"),
            id("guest", "p"),
            format!("assessment:cA:{}", &TOKEN[1..]),
            format!("assessment:cA:{}", TOKEN.to_uppercase()),
            format!("assessment:c=A:{TOKEN}"),
            format!("assessment::{TOKEN}"),
            format!("assessment:cA:{TOKEN}:more"),
        ] {
            assert_eq!(
                parse_worker_identity(&bad, "assessment").unwrap_err(),
                required,
                "{bad}"
            );
        }
        let invalid = "Invalid assessment attempt identity.";
        // Non-canonical: the last character's spare bits set.
        assert_eq!(
            parse_worker_identity(&format!("assessment:cB:{TOKEN}"), "assessment").unwrap_err(),
            invalid
        );
        // A lone last character decodes to nothing.
        assert_eq!(
            parse_worker_identity(&format!("assessment:c:{TOKEN}"), "assessment").unwrap_err(),
            invalid
        );
        // Not UTF-8: 0xff.
        assert_eq!(
            parse_worker_identity(&format!("assessment:_w:{TOKEN}"), "assessment").unwrap_err(),
            invalid
        );
    }
}
