//! The policy's config, checked as the plugin's `apply` checks it, with
//! its messages. (Play This Life:
//! `karaka/plugins/application-run-policy/index.mjs`, `apply`.)

use serde_json::{Map, Value};

use crate::MAX_SAFE_INTEGER;

/// An `application-run-policy` row's config, as Play This Life's
/// `karaka.cordis.yml` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPolicyConfig {
    /// The application whose sessions the policy bounds. Sessions another
    /// application owns, or none, are left alone. (`applicationId`.)
    pub application_id: String,
    /// Where usage records are posted. (`usageUrl`.)
    pub usage_url: String,
    /// The most steps one turn may start. (`maxSteps`.)
    pub max_steps: u64,
    /// The most time one turn may work, in milliseconds, not counting time
    /// spent waiting for a person. (`maxDurationMs`.)
    pub max_duration_ms: u64,
    /// The tools whose calls are checked against the log.
    /// (`applicationTools`.)
    pub application_tools: Vec<String>,
    /// The tools that must pass the turn's request id as `batchId`.
    /// (`requestIdTools`.)
    pub request_id_tools: Vec<String>,
}

/// The keys the plugin reads.
pub const KEYS: [&str; 6] = [
    "applicationId",
    "usageUrl",
    "maxSteps",
    "maxDurationMs",
    "applicationTools",
    "requestIdTools",
];

impl RunPolicyConfig {
    /// Reads `config`, in the plugin's order: the two strings, the two
    /// limits, then the two lists.
    ///
    /// The plugin ignores keys it doesn't read; the caller refuses them,
    /// as every row's are. A list's entries that aren't strings name no
    /// tool, so they are left out.
    ///
    /// # Errors
    ///
    /// `Application policy configuration is incomplete.`, `Invalid
    /// maxSteps.`, `Invalid maxDurationMs.`, or `Explicit application and
    /// request-bound tools are required.`
    pub fn from_json(config: &Map<String, Value>) -> Result<Self, String> {
        let text = |key: &str| match config.get(key) {
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            _ => None,
        };
        let (Some(application_id), Some(usage_url)) = (text("applicationId"), text("usageUrl"))
        else {
            return Err("Application policy configuration is incomplete.".into());
        };
        let limit = |key: &str| {
            config
                .get(key)
                .and_then(Value::as_f64)
                .filter(|n| n.fract() == 0.0 && *n >= 1.0 && *n <= MAX_SAFE_INTEGER as f64)
                .map(|n| n as u64)
                .ok_or(format!("Invalid {key}."))
        };
        let max_steps = limit("maxSteps")?;
        let max_duration_ms = limit("maxDurationMs")?;
        let (Some(Value::Array(application)), Some(Value::Array(request_id))) =
            (config.get("applicationTools"), config.get("requestIdTools"))
        else {
            return Err("Explicit application and request-bound tools are required.".into());
        };
        let names = |list: &[Value]| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        Ok(Self {
            application_id,
            usage_url,
            max_steps,
            max_duration_ms,
            application_tools: names(application),
            request_id_tools: names(request_id),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(value: Value) -> Result<RunPolicyConfig, String> {
        RunPolicyConfig::from_json(value.as_object().unwrap())
    }

    fn whole() -> Value {
        json!({
            "applicationId": "play-this-life",
            "usageUrl": "http://127.0.0.1:3002/api/agent/usage",
            "maxSteps": 100,
            "maxDurationMs": 600000,
            "applicationTools": ["skill", "mcp__play_this_life__readTasks"],
            "requestIdTools": []
        })
    }

    #[test]
    fn play_this_lifes_row_reads() {
        let config = read(whole()).unwrap();
        assert_eq!(config.max_steps, 100);
        assert_eq!(config.max_duration_ms, 600_000);
        assert_eq!(
            config.application_tools,
            ["skill", "mcp__play_this_life__readTasks"]
        );
        assert!(config.request_id_tools.is_empty());
    }

    #[test]
    fn each_mistake_has_the_plugins_message() {
        let with = |key: &str, value: Value| {
            let mut config = whole();
            config[key] = value;
            read(config).unwrap_err()
        };
        let incomplete = "Application policy configuration is incomplete.";
        assert_eq!(with("applicationId", json!("")), incomplete);
        assert_eq!(with("usageUrl", json!(7)), incomplete);
        for bad in [
            json!(0),
            json!(1.5),
            json!("3"),
            json!(9007199254740992_u64),
        ] {
            assert_eq!(with("maxSteps", bad.clone()), "Invalid maxSteps.");
            assert_eq!(with("maxDurationMs", bad), "Invalid maxDurationMs.");
        }
        let lists = "Explicit application and request-bound tools are required.";
        assert_eq!(with("applicationTools", json!("skill")), lists);
        assert_eq!(with("requestIdTools", Value::Null), lists);
        // The strings come first, then the limits, then the lists.
        let mut config = whole();
        config["maxSteps"] = json!(0);
        config["applicationTools"] = json!(null);
        assert_eq!(read(config).unwrap_err(), "Invalid maxSteps.");
    }
}
