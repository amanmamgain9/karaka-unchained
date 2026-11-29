//! The row's config. (Play This Life: `apply`'s checks in
//! `karaka/plugins/delegated-access/index.mjs`.)

use reqwest::Url;
use serde_json::{Map, Value};

/// The row's keys.
pub const KEYS: [&str; 4] = ["applicationId", "admissionUrl", "origins", "chatAgentId"];

/// (Play This Life: the row's `config`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegatedAccessConfig {
    /// The one application whose browsers this admits, and whose tokens
    /// open the probe. Play This Life reads `KARAKA_APPLICATION_ID`, else
    /// `play-this-life`; the row names it. (`applicationId`.)
    pub application_id: String,
    /// The application's admission endpoint. (`admissionUrl`.)
    pub admission_url: Url,
    /// The browser origins allowed, each exactly an origin. (`origins`.)
    pub origins: Vec<String>,
    /// The preset a browser chat runs under: Play This Life's literal
    /// `main-agent` unless the row names another. (`chatAgentId`.)
    pub chat_agent_id: String,
}

impl DelegatedAccessConfig {
    /// Reads a row's config, with Play This Life's checks: the admission
    /// URL HTTPS, or HTTP to a loopback host, with no credentials or
    /// fragment; the origins a non-empty list, each exactly its own
    /// origin. The caller refuses unknown keys.
    ///
    /// # Errors
    ///
    /// `Admission requires HTTPS or a loopback URL.`, `Exact browser
    /// origins are required.`, `Invalid URL`, or a missing
    /// `applicationId`.
    pub fn from_json(config: &Map<String, Value>) -> Result<Self, String> {
        let application_id = match config.get("applicationId") {
            Some(Value::String(id)) if !id.is_empty() => id.clone(),
            _ => return Err("\"applicationId\" must be a non-empty string".into()),
        };
        let invalid = || "Invalid URL".to_owned();
        let url = match config.get("admissionUrl") {
            Some(Value::String(url)) => url,
            _ => return Err(invalid()),
        };
        let admission_url = Url::parse(url).map_err(|_| invalid())?;
        let loopback = matches!(
            admission_url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        );
        if !(admission_url.scheme() == "https" || admission_url.scheme() == "http" && loopback)
            || !admission_url.username().is_empty()
            || admission_url.password().is_some()
            || admission_url.fragment().is_some()
        {
            return Err("Admission requires HTTPS or a loopback URL.".into());
        }
        let required = || "Exact browser origins are required.".to_owned();
        let Some(Value::Array(listed)) = config.get("origins") else {
            return Err(required());
        };
        if listed.is_empty() {
            return Err(required());
        }
        let mut origins = Vec::with_capacity(listed.len());
        for origin in listed {
            let Value::String(origin) = origin else {
                return Err(invalid());
            };
            let parsed = Url::parse(origin).map_err(|_| invalid())?;
            if parsed.origin().ascii_serialization() != *origin {
                return Err(required());
            }
            origins.push(origin.clone());
        }
        let chat_agent_id = match config.get("chatAgentId") {
            None | Some(Value::Null) => crate::chat::DEFAULT_CHAT_AGENT.to_owned(),
            Some(Value::String(id)) if !id.trim().is_empty() => id.clone(),
            Some(_) => return Err("\"chatAgentId\" must be a non-empty string".into()),
        };
        Ok(Self {
            application_id,
            admission_url,
            origins,
            chat_agent_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(value: Value) -> Result<DelegatedAccessConfig, String> {
        DelegatedAccessConfig::from_json(value.as_object().unwrap())
    }

    #[test]
    fn the_admission_url_and_origins_are_checked_as_play_this_life_does() {
        let ok = |url: &str| {
            read(
                json!({ "applicationId": "app", "admissionUrl": url, "origins": ["https://app.example"] }),
            )
        };
        for url in [
            "https://app.example/api/agent/admission",
            "http://localhost:3002/api/agent/admission",
            "http://127.0.0.1:3002/a",
            "http://[::1]:3002/a",
        ] {
            assert!(ok(url).is_ok(), "{url}");
        }
        for url in [
            "http://app.example/a",
            "https://user:pass@app.example/a",
            "https://app.example/a#x",
            "ftp://127.0.0.1/a",
        ] {
            assert_eq!(
                ok(url).unwrap_err(),
                "Admission requires HTTPS or a loopback URL.",
                "{url}"
            );
        }
        assert_eq!(ok("not a url").unwrap_err(), "Invalid URL");
        let origins = |origins: Value| {
            read(
                json!({ "applicationId": "app", "admissionUrl": "https://a.example/x", "origins": origins }),
            )
        };
        assert_eq!(
            origins(json!([])).unwrap_err(),
            "Exact browser origins are required."
        );
        assert_eq!(
            origins(json!(["https://app.example/"])).unwrap_err(),
            "Exact browser origins are required."
        );
        assert_eq!(origins(json!(["nope"])).unwrap_err(), "Invalid URL");
        assert_eq!(
            origins(json!(["https://app.example", "http://localhost:3002"]))
                .unwrap()
                .origins,
            ["https://app.example", "http://localhost:3002"]
        );
        assert!(
            read(
                json!({ "admissionUrl": "https://a.example/x", "origins": ["https://a.example"] })
            )
            .unwrap_err()
            .contains("applicationId")
        );
    }
}
