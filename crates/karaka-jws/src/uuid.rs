//! Random ids, as JavaScript's `crypto.randomUUID()` makes them: version
//! 4, lowercase. dsh names sessions `session-${randomUUID()}` and gives
//! messages, compactions and requests `randomUUID()` ids; every Karaka
//! crate that does the same gets them here, `karaka-session` by
//! re-export. Service tokens' `jti`s are the same ids. It lives in this
//! crate, the lowest both use, beside the other random source.

use ring::rand::{SecureRandom, SystemRandom};

/// A random version-4 UUID, or `None` if the system's random source
/// failed, which ring reports only on a broken platform.
pub fn try_random_uuid() -> Option<String> {
    let mut bytes = [0_u8; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// A random version-4 UUID, as `randomUUID` writes it.
///
/// # Panics
///
/// The system's random source failed (see [`try_random_uuid`]).
pub fn random_uuid() -> String {
    try_random_uuid().expect("the system's random source is available")
}

#[cfg(test)]
mod tests {
    use super::random_uuid;

    #[test]
    fn a_uuid_is_version_4_lowercase_and_fresh() {
        let id = random_uuid();
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('4'), "{id}");
        assert!(matches!(&parts[3][..1], "8" | "9" | "a" | "b"), "{id}");
        assert!(
            id.chars()
                .all(|c| c == '-' || c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(random_uuid(), id);
    }
}
