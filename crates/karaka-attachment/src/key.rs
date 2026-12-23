use crate::{AttachmentError, AttachmentErrorKind};

/// The longest a key's chat part may be: a file name's limit on Linux.
const MAX_CHAT: usize = 255;

/// Where a photo is kept, on disk and in the lasting store:
/// `<chat>/<hash>`. An application computes the same key from a log's
/// reference, to show the photo itself.
///
/// - `<hash>` is the attachment id without its `sha256:`, 64 lower-case hex
///   digits.
/// - `<chat>` is the chat's id in UTF-8, in which `A-Z`, `a-z`, `0-9`, `-`
///   and `_` stay, and every other byte becomes `=` and its two upper-case
///   hex digits.
///
/// | Chat id | `<chat>` |
/// | --- | --- |
/// | `3f2a-Main_1` | `3f2a-Main_1` |
/// | `user:42` | `user=3A42` |
/// | `a/b c` | `a=2Fb=20c` |
/// | `..` | `=2E=2E` |
/// | `é=` | `=C3=A9=3D` |
///
/// So two chats never share a key, and none is a path out of its folder.
/// It is percent-encoding with `=`, since Supabase refuses a `%` in a key.
/// (Karaka's own: dsh's is `objects/<first two digits>/<hash>`.)
///
/// # Errors
///
/// [`AttachmentErrorKind::InvalidRef`]: an id that isn't dsh's
/// `sha256:<64 hex>`, or a chat id that is empty or over 255 bytes once
/// written so.
pub fn attachment_key(session_id: &str, attachment_id: &str) -> Result<String, AttachmentError> {
    let invalid = |message: &str| AttachmentError::new(AttachmentErrorKind::InvalidRef, message);
    let hash = attachment_id
        .strip_prefix("sha256:")
        .filter(|hash| hash.len() == 64)
        .filter(|hash| hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| invalid("Attachment reference is invalid."))?;
    let mut key = String::new();
    for byte in session_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => key.push(byte.into()),
            _ => key.push_str(&format!("={byte:02X}")),
        }
    }
    if key.is_empty() || key.len() > MAX_CHAT {
        return Err(invalid("This chat's id can't be used to keep images."));
    }
    key.push('/');
    key.push_str(hash);
    Ok(key)
}
