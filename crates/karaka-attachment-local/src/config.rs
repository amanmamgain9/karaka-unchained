//! The row's config.

use std::path::PathBuf;
use std::time::Duration;

use karaka_attachment::ImageLimits;
use serde_json::{Map, Value};

/// The row's keys: ours, then the limits, by dsh's names where it has them.
const KEYS: [&str; 8] = [
    "path",
    "maxAgeDays",
    "maxBytes",
    "maxImageBytes",
    "maxImageDimension",
    "maxImagesPerMessage",
    "maxImagesPerChat",
    "maxChatImageBytes",
];

const DAY: u64 = 24 * 60 * 60;

/// (dsh: `Config`, `attachment-local/src/index.ts:60-84`, less what
/// resizing needs, and `dshHome`, whose place `path` takes.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentLocalConfig {
    /// The folder. `None` is dsh's, `attachments/v1` in the harness home,
    /// which the caller knows. (`path`.)
    pub path: Option<PathBuf>,
    /// How long a photo nothing has read stays here once the lasting store
    /// has it. 7 days. (`maxAgeDays`.)
    pub max_age: Duration,
    /// The most the photos may take before those the lasting store has are
    /// deleted, the least recently used first. 5 GB. (`maxBytes`.)
    pub max_bytes: u64,
    pub limits: ImageLimits,
}

impl Default for AttachmentLocalConfig {
    fn default() -> Self {
        Self {
            path: None,
            max_age: Duration::from_secs(7 * DAY),
            max_bytes: 5_000_000_000,
            limits: ImageLimits::default(),
        }
    }
}

/// Reads a row's config, each key left out at its default.
///
/// # Errors
///
/// The key that is unknown or wrong, and what it must be.
pub fn resolve_config(config: &Value) -> Result<AttachmentLocalConfig, String> {
    let Value::Object(map) = config else {
        return Err("config must be a mapping".into());
    };
    if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!(
            "unknown key \"{key}\"; it may have {}",
            KEYS.join(", ")
        ));
    }
    let path = match map.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.is_empty() => Some(path.into()),
        Some(_) => return Err("\"path\" must be a non-empty string".into()),
    };
    let default = AttachmentLocalConfig::default();
    let limits = default.limits;
    Ok(AttachmentLocalConfig {
        path,
        max_age: positive::<u32>(map, "maxAgeDays")?.map_or(default.max_age, |days| {
            Duration::from_secs(u64::from(days) * DAY)
        }),
        max_bytes: positive(map, "maxBytes")?.unwrap_or(default.max_bytes),
        limits: ImageLimits {
            max_image_bytes: positive(map, "maxImageBytes")?.unwrap_or(limits.max_image_bytes),
            max_image_dimension: positive(map, "maxImageDimension")?
                .unwrap_or(limits.max_image_dimension),
            max_images_per_message: positive(map, "maxImagesPerMessage")?
                .unwrap_or(limits.max_images_per_message),
            max_images_per_chat: positive(map, "maxImagesPerChat")?
                .unwrap_or(limits.max_images_per_chat),
            max_chat_image_bytes: positive(map, "maxChatImageBytes")?
                .unwrap_or(limits.max_chat_image_bytes),
        },
    })
}

/// A whole number above 0 that fits `T`, or `None` when `key` isn't there.
fn positive<T: TryFrom<u64>>(map: &Map<String, Value>, key: &str) -> Result<Option<T>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|number| *number > 0)
            .and_then(|number| T::try_from(number).ok())
            .map(Some)
            .ok_or(format!("\"{key}\" must be a positive integer")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_row_reads_with_its_defaults_and_each_key() {
        let default = resolve_config(&json!({})).unwrap();
        assert_eq!(default, AttachmentLocalConfig::default());
        assert_eq!(default.max_age, Duration::from_secs(604_800));
        let config = resolve_config(&json!({
            "path": "/photos", "maxAgeDays": 2, "maxBytes": 9, "maxImageBytes": 1,
            "maxImageDimension": 2, "maxImagesPerMessage": 3, "maxImagesPerChat": 4,
            "maxChatImageBytes": 5,
        }));
        assert_eq!(
            config.unwrap(),
            AttachmentLocalConfig {
                path: Some("/photos".into()),
                max_age: Duration::from_secs(172_800),
                max_bytes: 9,
                limits: ImageLimits {
                    max_image_bytes: 1,
                    max_image_dimension: 2,
                    max_images_per_message: 3,
                    max_images_per_chat: 4,
                    max_chat_image_bytes: 5,
                },
            }
        );
    }

    #[test]
    fn a_wrong_row_says_which_key() {
        for (row, message) in [
            (json!([]), "config must be a mapping"),
            (json!({ "path": "" }), "\"path\" must be a non-empty string"),
            (
                json!({ "maxAgeDays": 0 }),
                "\"maxAgeDays\" must be a positive integer",
            ),
            (
                json!({ "maxBytes": 1.5 }),
                "\"maxBytes\" must be a positive integer",
            ),
            (
                json!({ "maxImageDimension": 4_294_967_296_u64 }),
                "\"maxImageDimension\" must be a positive integer",
            ),
            (
                json!({ "dshHome": "/h" }),
                "unknown key \"dshHome\"; it may have path, maxAgeDays, maxBytes, maxImageBytes, \
                 maxImageDimension, maxImagesPerMessage, maxImagesPerChat, maxChatImageBytes",
            ),
        ] {
            assert_eq!(resolve_config(&row).unwrap_err(), message, "{row}");
        }
    }
}
