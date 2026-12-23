//! The row's config.

use std::fmt;
use std::time::Duration;

use karaka_attachment::ImageLimits;
use reqwest::Url;
use serde_json::{Map, Value};

/// The row's keys.
pub const KEYS: [&str; 4] = ["applicationId", "url", "timeoutMs", "limits"];

/// The keys of `limits`, those of [`ImageLimits`].
const LIMITS: [&str; 5] = [
    "maxImageBytes",
    "maxImageDimension",
    "maxImagesPerMessage",
    "maxImagesPerChat",
    "maxChatImageBytes",
];

/// How long the application may take over one call: admission's 15 s.
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentApplicationConfig {
    /// The application whose chats these photos are in. (`applicationId`.)
    pub application_id: String,
    /// Where it answers both calls. (`url`.)
    pub url: Url,
    /// The longest a whole call may take, its body included.
    /// (`timeoutMs`.)
    pub timeout: Duration,
    /// Each one left out is [`ImageLimits`]' default. (`limits`.)
    pub limits: ImageLimits,
}

/// Leaves the URL's query out, which may hold a secret.
impl fmt::Debug for AttachmentApplicationConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachmentApplicationConfig")
            .field("application_id", &self.application_id)
            .field("host", &self.url.host_str())
            .field("timeout", &self.timeout)
            .field("limits", &self.limits)
            .finish()
    }
}

impl AttachmentApplicationConfig {
    /// Reads a row's config. The URL is checked as delegated access checks
    /// `admissionUrl`: HTTPS, or HTTP to a loopback host, with no
    /// credentials or fragment. The caller refuses unknown keys, but for
    /// those of `limits`.
    ///
    /// # Errors
    ///
    /// The key that is missing or wrong, and what it must be.
    pub fn from_json(config: &Map<String, Value>) -> Result<Self, String> {
        let application_id = match config.get("applicationId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => return Err("\"applicationId\" must be a non-empty string".into()),
        };
        let url = match config.get("url") {
            Some(Value::String(url)) => {
                Url::parse(url).map_err(|_| "\"url\" isn't a URL".to_owned())?
            }
            _ => return Err("\"url\" must be a string".into()),
        };
        let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("\"url\" must be HTTPS or a loopback URL, with no credentials".into());
        }
        let timeout = positive(config, "timeoutMs")?.map_or(TIMEOUT, Duration::from_millis);
        let limits = match config.get("limits") {
            None | Some(Value::Null) => ImageLimits::default(),
            Some(Value::Object(limits)) => {
                read_limits(limits).map_err(|error| format!("\"limits\": {error}"))?
            }
            Some(_) => return Err("\"limits\" must be a mapping".into()),
        };
        Ok(Self {
            application_id,
            url,
            timeout,
            limits,
        })
    }
}

fn read_limits(map: &Map<String, Value>) -> Result<ImageLimits, String> {
    if let Some(key) = map.keys().find(|key| !LIMITS.contains(&key.as_str())) {
        return Err(format!(
            "unknown key \"{key}\"; it may have {}",
            LIMITS.join(", ")
        ));
    }
    let default = ImageLimits::default();
    Ok(ImageLimits {
        max_image_bytes: positive(map, "maxImageBytes")?.unwrap_or(default.max_image_bytes),
        max_image_dimension: positive(map, "maxImageDimension")?
            .unwrap_or(default.max_image_dimension),
        max_images_per_message: positive(map, "maxImagesPerMessage")?
            .unwrap_or(default.max_images_per_message),
        max_images_per_chat: positive(map, "maxImagesPerChat")?
            .unwrap_or(default.max_images_per_chat),
        max_chat_image_bytes: positive(map, "maxChatImageBytes")?
            .unwrap_or(default.max_chat_image_bytes),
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

    fn read(value: Value) -> Result<AttachmentApplicationConfig, String> {
        AttachmentApplicationConfig::from_json(value.as_object().unwrap())
    }

    #[test]
    fn a_row_reads_with_its_defaults_and_each_limit() {
        let config = read(json!({ "applicationId": "app", "url": "https://app.example/i" }));
        let config = config.unwrap();
        assert_eq!(config.timeout, Duration::from_secs(15));
        assert_eq!(config.limits, ImageLimits::default());

        let config = read(json!({
            "applicationId": "app", "url": "http://localhost:3002/i", "timeoutMs": 500,
            "limits": { "maxImageBytes": 1, "maxImageDimension": 2, "maxImagesPerMessage": 3,
                        "maxImagesPerChat": 4, "maxChatImageBytes": 5 },
        }))
        .unwrap();
        assert_eq!(config.timeout, Duration::from_millis(500));
        assert_eq!(
            config.limits,
            ImageLimits {
                max_image_bytes: 1,
                max_image_dimension: 2,
                max_images_per_message: 3,
                max_images_per_chat: 4,
                max_chat_image_bytes: 5,
            }
        );
        let one = read(json!({ "applicationId": "app", "url": "http://[::1]/i",
                               "limits": { "maxImagesPerChat": 4 } }));
        assert_eq!(
            one.unwrap().limits,
            ImageLimits {
                max_images_per_chat: 4,
                ..ImageLimits::default()
            }
        );
    }

    #[test]
    fn a_wrong_row_says_which_key() {
        let url = "\"url\" must be HTTPS or a loopback URL, with no credentials";
        let positive = |key: &str| format!("\"{key}\" must be a positive integer");
        let with = |key: &str, value: Value| {
            let mut row = json!({ "applicationId": "app", "url": "https://app.example/i" });
            row[key] = value;
            row
        };
        for (row, message) in [
            (
                with("applicationId", json!("")),
                "\"applicationId\" must be a non-empty string".to_owned(),
            ),
            (with("url", json!(null)), "\"url\" must be a string".into()),
            (with("url", json!("nope")), "\"url\" isn't a URL".into()),
            (with("url", json!("http://app.example/i")), url.into()),
            (with("url", json!("https://u:p@app.example/i")), url.into()),
            (with("url", json!("https://app.example/i#x")), url.into()),
            (with("url", json!("ftp://127.0.0.1/i")), url.into()),
            (with("timeoutMs", json!(0)), positive("timeoutMs")),
            (with("timeoutMs", json!("9")), positive("timeoutMs")),
            (
                with("limits", json!([])),
                "\"limits\" must be a mapping".into(),
            ),
            (
                with("limits", json!({ "maxImageBytes": 1.5 })),
                format!("\"limits\": {}", positive("maxImageBytes")),
            ),
            (
                with("limits", json!({ "maxImageDimension": 4_294_967_296_u64 })),
                format!("\"limits\": {}", positive("maxImageDimension")),
            ),
            (
                with("limits", json!({ "maxPixels": 1 })),
                "\"limits\": unknown key \"maxPixels\"; it may have maxImageBytes, \
                 maxImageDimension, maxImagesPerMessage, maxImagesPerChat, maxChatImageBytes"
                    .into(),
            ),
        ] {
            assert_eq!(read(row.clone()).unwrap_err(), message, "{row}");
        }
    }
}
