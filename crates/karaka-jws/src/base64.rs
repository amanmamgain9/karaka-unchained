//! Base64, both alphabets, as the JWT and PEM pieces need them.

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn decode_with(text: &str, alphabet: &[u8; 64]) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    for byte in text.bytes() {
        let value = alphabet.iter().position(|&known| known == byte)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    // A lone sixth of a byte can't be the end of any encoding.
    if bits >= 6 {
        return None;
    }
    Some(out)
}

/// Unpadded base64url, as a JWS segment is written.
pub fn decode_url(text: &str) -> Option<Vec<u8>> {
    if text.contains('=') {
        return None;
    }
    decode_with(text, URL)
}

/// Standard base64, whitespace ignored, as PEM bodies are written.
pub fn decode_standard(text: &str) -> Option<Vec<u8>> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    decode_with(&compact, STANDARD)
}

/// Standard base64 in its one canonical form: padded, with no whitespace
/// and no stray bits at the end. `None` for anything else, empty text
/// included. (dsh: `decodeCanonicalBase64`, `attachment/src/admission.ts:16`.)
///
/// It decodes in the text's own memory, as a photo's text is large.
pub fn decode_canonical(text: String) -> Option<Vec<u8>> {
    /// Each letter's value, and [`NONE`] for what isn't one.
    const VALUES: [u8; 256] = {
        let mut values = [NONE; 256];
        let mut value = 0;
        while value < STANDARD.len() {
            values[STANDARD[value] as usize] = value as u8;
            value += 1;
        }
        values
    };
    const NONE: u8 = 0xFF;

    let mut bytes = text.into_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let padding = bytes.iter().rev().take(2).take_while(|b| **b == b'=');
    let letters = bytes.len() - padding.count();
    let mut end = 0;
    for start in (0..letters).step_by(4) {
        // The last group may be 2 or 3 letters, which hold 1 or 2 bytes.
        let count = (letters - start).min(4);
        let mut group = 0_u32;
        for at in start..start + count {
            let value = VALUES[bytes[at] as usize];
            if value == NONE {
                return None;
            }
            group = group << 6 | u32::from(value);
        }
        let [_, decoded @ ..] = (group << (6 * (4 - count))).to_be_bytes();
        let (decoded, stray) = decoded.split_at(count - 1);
        if stray.iter().any(|byte| *byte != 0) {
            return None;
        }
        bytes[end..end + decoded.len()].copy_from_slice(decoded);
        end += decoded.len();
    }
    bytes.truncate(end);
    Some(bytes)
}

/// Unpadded base64url of `bytes`.
pub fn encode_url(bytes: &[u8]) -> String {
    encode_with(bytes, URL, false)
}

/// Padded standard base64 of `bytes`.
pub fn encode_standard(bytes: &[u8]) -> String {
    encode_with(bytes, STANDARD, true)
}

fn encode_with(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |value, (index, byte)| {
                value | (u32::from(*byte) << (16 - 8 * index))
            });
        let chars = chunk.len() + 1;
        for index in 0..4 {
            if index < chars {
                out.push(alphabet[((value >> (18 - 6 * index)) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{decode_canonical, encode_standard};

    #[test]
    fn canonical_base64_is_the_only_kind_decoded() {
        let bytes: Vec<u8> = (0..=255).collect();
        for length in 1..bytes.len() {
            let text = encode_standard(&bytes[..length]);
            assert_eq!(decode_canonical(text).as_deref(), Some(&bytes[..length]));
        }
        for text in [
            "", "A", "AQ", "AQI", "AQID=", "A===", "====", "AQ=D", "AQ==AQID", "AQID\n", "AQ I",
            "_-8=", "AR==", "AQJ=", "AQIé",
        ] {
            assert_eq!(decode_canonical(text.to_owned()), None, "{text:?}");
        }
    }
}
