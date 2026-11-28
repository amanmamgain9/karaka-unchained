//! The plugin's config. (Play This Life: `assessment-events/index.mjs`,
//! `apply`, and its row in `karaka.cordis.yml`.)

use std::path::PathBuf;

use serde_json::{Map, Value};

/// An `assessment-events` row's config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssessmentEventsConfig {
    /// The variable holding the doorbell's database URL; without it there
    /// is no doorbell. (`urlEnvironment`, `KARAKA_DATABASE_URL` by
    /// default.)
    pub url_environment: String,
    /// The database's CA, when `KARAKA_DATABASE_SSL_CA` doesn't hold it.
    /// (`caFile`.)
    pub ca_file: Option<PathBuf>,
    /// `false` turns the doorbell's TLS off, on loopback only. (`ssl`.)
    pub ssl: bool,
    /// The application, tenant, issuer and key id a browser's events
    /// credential must name. (`applicationId`, `tenantId`, `issuer`,
    /// `keyId`.)
    pub application_id: String,
    pub tenant_id: String,
    pub issuer: String,
    /// The events credential's audience is this, then `:events`.
    /// (`audience`.)
    pub audience: String,
    pub key_id: String,
    /// The browser origins allowed, each exactly an origin. (`origins`.)
    pub origins: Vec<String>,
}

/// The keys a row's config may have.
pub const KEYS: [&str; 9] = [
    "urlEnvironment",
    "caFile",
    "ssl",
    "applicationId",
    "tenantId",
    "issuer",
    "audience",
    "keyId",
    "origins",
];

impl AssessmentEventsConfig {
    /// Reads a row's config. The plugin checks only the origins; the
    /// strings it compares a credential's claims with are required here,
    /// since a missing one would compare equal to a missing claim.
    ///
    /// # Errors
    ///
    /// `Exact browser origins are required.`, `Invalid URL` for an origin
    /// that isn't a URL, or a missing or mistyped key.
    pub fn from_json(config: &Map<String, Value>, at: &str) -> Result<Self, String> {
        let origins = match config.get("origins") {
            Some(Value::Array(origins)) if !origins.is_empty() => origins,
            _ => return Err("Exact browser origins are required.".into()),
        };
        let mut exact = Vec::with_capacity(origins.len());
        for origin in origins {
            let text = match origin {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            if origin_of(&text)? != text {
                return Err("Exact browser origins are required.".into());
            }
            exact.push(text);
        }
        let string = |key: &str| match config.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("{at}: \"{key}\" must be a string")),
        };
        let required = |key: &str| string(key)?.ok_or(format!("{at} needs \"{key}\""));
        let ssl = match config.get("ssl") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(ssl)) => *ssl,
            Some(_) => return Err(format!("{at}: \"ssl\" must be true or false")),
        };
        Ok(Self {
            url_environment: string("urlEnvironment")?
                .unwrap_or_else(|| "KARAKA_DATABASE_URL".into()),
            ca_file: string("caFile")?.map(PathBuf::from),
            ssl,
            application_id: required("applicationId")?,
            tenant_id: required("tenantId")?,
            issuer: required("issuer")?,
            audience: required("audience")?,
            key_id: required("keyId")?,
            origins: exact,
        })
    }
}

/// WHATWG's `new URL(text).origin`, for what an origin check needs: the
/// scheme, host and port of an `http` or `https` URL, the host lowercased
/// and a default port left out; `null` for any other scheme.
///
/// # Errors
///
/// `Invalid URL` for text `new URL` refuses.
pub fn origin_of(text: &str) -> Result<String, String> {
    let invalid = || "Invalid URL".to_owned();
    let text = text.trim_matches(|c: char| c <= ' ');
    let (scheme, rest) = text.split_once(':').ok_or_else(invalid)?;
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid_scheme {
        return Err(invalid());
    }
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return Ok("null".into()),
    };
    let rest = rest.trim_start_matches(['/', '\\']);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = if host_port.starts_with('[') {
        let close = host_port.find(']').ok_or_else(invalid)?;
        let (host, port) = host_port.split_at(close + 1);
        (host, port.strip_prefix(':'))
    } else {
        match host_port.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '[' | ']' | ':'))
    {
        return Err(invalid());
    }
    let host = host.to_ascii_lowercase();
    let port = match port {
        None | Some("") => None,
        Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => {
            let port: u16 = port.parse().map_err(|_| invalid())?;
            (port != default).then_some(port)
        }
        Some(_) => return Err(invalid()),
    };
    Ok(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(origins: Value) -> Result<AssessmentEventsConfig, String> {
        let config = json!({
            "applicationId": "play-this-life", "tenantId": "play-this-life",
            "issuer": "http://localhost:3002", "audience": "play-this-life-karaka",
            "keyId": "play-this-life-browser-v1", "origins": origins
        });
        AssessmentEventsConfig::from_json(config.as_object().unwrap(), "row")
    }

    #[test]
    fn only_exact_origins_pass() {
        let config = row(json!(["http://localhost:3002", "https://app.example"])).unwrap();
        assert_eq!(
            config.origins,
            ["http://localhost:3002", "https://app.example"]
        );
        assert_eq!(config.url_environment, "KARAKA_DATABASE_URL");
        assert!(config.ssl);
        let exact = "Exact browser origins are required.";
        for bad in [
            json!([]),
            json!("http://localhost:3002"),
            json!(["http://localhost:3002/"]),
            json!(["https://app.example:443"]),
            json!(["HTTPS://app.example"]),
            json!(["https://App.example"]),
            json!(["https://app.example/path"]),
            json!(["chrome-extension://abc"]),
        ] {
            assert_eq!(row(bad.clone()).unwrap_err(), exact, "{bad}");
        }
        assert_eq!(row(json!(["not a url"])).unwrap_err(), "Invalid URL");
        assert_eq!(origin_of("http://h:8080/x?y").unwrap(), "http://h:8080");
    }
}
