//! A random (version 4) UUID, as dsh's `randomUUID()` gives a compaction
//! and a checkpoint their ids (`region.ts:204`, `llm/src/message.ts:226`).

use ring::rand::{SecureRandom, SystemRandom};

/// A fresh UUID, from the system's random source.
///
/// # Panics
///
/// The system has no random source, which ring reports only on a broken
/// platform.
pub(crate) fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system's random source works");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}
