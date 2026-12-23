//! The `attachment-s3` row's config.

use std::time::Duration;

use karaka_credentials::CredentialRef;
use reqwest::Url;
use serde_json::{Map, Value};

use crate::signature::is_unreserved;

/// The row's keys.
pub const KEYS: [&str; 7] = [
    "endpoint",
    "region",
    "bucket",
    "prefix",
    "accessKeyIdCredential",
    "secretAccessKeyCredential",
    "timeoutMs",
];

/// How long one call may take. A photo is a few megabytes.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Where the photos are kept, and the names of the keys to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentS3Config {
    /// The store's S3 address, which may have a path: Supabase's is
    /// `https://<ref>.storage.supabase.co/storage/v1/s3`. (`endpoint`.)
    pub endpoint: Url,
    /// The region requests are signed for. (`region`.)
    pub region: String,
    /// It must exist already. (`bucket`.)
    pub bucket: String,
    /// What every photo's key starts with, `photos` by default. Empty for
    /// nothing. (`prefix`.)
    pub prefix: String,
    /// (`accessKeyIdCredential`.)
    pub access_key_id: CredentialRef,
    /// (`secretAccessKeyCredential`.)
    pub secret_access_key: CredentialRef,
    /// The longest a request may take, its answer's body included.
    /// (`timeoutMs`.)
    pub timeout: Duration,
}

impl AttachmentS3Config {
    /// Reads the row's config.
    ///
    /// # Errors
    ///
    /// The key that is missing, unknown or wrong, and what it must be.
    pub fn from_json(config: &Map<String, Value>) -> Result<Self, String> {
        if let Some(key) = config.keys().find(|key| !KEYS.contains(&key.as_str())) {
            return Err(format!(
                "unknown key \"{key}\"; it may have {}",
                KEYS.join(", ")
            ));
        }
        let region = string(config, "region")?;
        if !region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err("\"region\" may have only letters, digits and \"-\"".into());
        }
        let bucket = string(config, "bucket")?;
        if bucket.contains('/') || !is_object_path(&bucket) {
            return Err("\"bucket\" must be a bucket's name".into());
        }
        let prefix = match config.get("prefix") {
            None | Some(Value::Null) => "photos".to_owned(),
            Some(Value::String(prefix)) if prefix.is_empty() || is_object_path(prefix) => {
                prefix.clone()
            }
            Some(_) => {
                return Err(
                    "\"prefix\" must be a path such as \"photos\", with no \"/\" at either end, \
                     or empty"
                        .into(),
                );
            }
        };
        let timeout = match config.get("timeoutMs") {
            None | Some(Value::Null) => TIMEOUT,
            Some(value) => value
                .as_u64()
                .filter(|number| *number > 0)
                .map(Duration::from_millis)
                .ok_or("\"timeoutMs\" must be a positive integer")?,
        };
        Ok(Self {
            endpoint: endpoint(&string(config, "endpoint")?)?,
            region,
            bucket,
            prefix,
            access_key_id: credential(config, "accessKeyIdCredential")?,
            secret_access_key: credential(config, "secretAccessKeyCredential")?,
            timeout,
        })
    }
}

/// Whether every segment of `path` can be sent as it is: a URL drops `.` and
/// `..`, so the store would see another path than the signed one.
pub(crate) fn is_object_path(path: &str) -> bool {
    path.split('/')
        .all(|segment| !matches!(segment, "" | "." | ".."))
}

/// The path may have only characters that are never percent-encoded, so that
/// the one signed is the one sent.
fn endpoint(text: &str) -> Result<Url, String> {
    let url = Url::parse(text).map_err(|_| "\"endpoint\" isn't a URL".to_owned())?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "\"endpoint\" must be HTTPS or a loopback URL, with no credentials, query or fragment"
                .into(),
        );
    }
    if !url
        .path()
        .bytes()
        .all(|byte| byte == b'/' || is_unreserved(byte))
    {
        return Err(
            "\"endpoint\" may have only letters, digits, \"-\", \".\", \"_\" and \"~\" in its path"
                .into(),
        );
    }
    Ok(url)
}

fn credential(config: &Map<String, Value>, key: &str) -> Result<CredentialRef, String> {
    // The error leaves the value out: it may be the secret itself, put here
    // by mistake.
    CredentialRef::new(string(config, key)?).map_err(|_| {
        format!("\"{key}\" must name a credential, such as S3_KEY; it can't be the key itself")
    })
}

fn string(config: &Map<String, Value>, key: &str) -> Result<String, String> {
    match config.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        _ => Err(format!("\"{key}\" must be a non-empty string")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A good row, with `key` set to `value`.
    fn row_with(key: &str, value: Value) -> Value {
        let mut row = json!({
            "endpoint": "https://ref.storage.supabase.co/storage/v1/s3",
            "region": "eu-west-1",
            "bucket": "chat-photos",
            "accessKeyIdCredential": "S3_KEY_ID",
            "secretAccessKeyCredential": "S3_SECRET",
        });
        row[key] = value;
        row
    }

    fn read(row: &Value) -> Result<AttachmentS3Config, String> {
        AttachmentS3Config::from_json(row.as_object().unwrap())
    }

    #[test]
    fn a_row_reads_with_its_defaults_and_each_key() {
        let config = read(&row_with("prefix", Value::Null)).unwrap();
        assert_eq!(
            config,
            AttachmentS3Config {
                endpoint: Url::parse("https://ref.storage.supabase.co/storage/v1/s3").unwrap(),
                region: "eu-west-1".into(),
                bucket: "chat-photos".into(),
                prefix: "photos".into(),
                access_key_id: CredentialRef::new("S3_KEY_ID").unwrap(),
                secret_access_key: CredentialRef::new("S3_SECRET").unwrap(),
                timeout: Duration::from_secs(30),
            }
        );
        let timeout = read(&row_with("timeoutMs", json!(500))).unwrap().timeout;
        assert_eq!(timeout, Duration::from_millis(500));
        for prefix in ["", "app/photos"] {
            assert_eq!(
                read(&row_with("prefix", json!(prefix))).unwrap().prefix,
                prefix
            );
        }
        for endpoint in [
            "https://s3.eu-west-1.amazonaws.com",
            "http://localhost:9000/",
            "http://127.0.0.1:9000",
            "http://[::1]:9000/s3/",
        ] {
            read(&row_with("endpoint", json!(endpoint))).unwrap();
        }
    }

    #[test]
    fn a_wrong_row_says_which_key() {
        let not_a_string = |key: &str| format!("\"{key}\" must be a non-empty string");
        let endpoint =
            "\"endpoint\" must be HTTPS or a loopback URL, with no credentials, query or fragment";
        let endpoint_path = "\"endpoint\" may have only letters, digits, \"-\", \".\", \"_\" and \
                             \"~\" in its path";
        let region = "\"region\" may have only letters, digits and \"-\"";
        let bucket = "\"bucket\" must be a bucket's name";
        let prefix = "\"prefix\" must be a path such as \"photos\", with no \"/\" at either end, \
                      or empty";
        let timeout = "\"timeoutMs\" must be a positive integer";
        let mut cases: Vec<(&str, Value, String)> = vec![
            ("endpoint", json!("nope"), "\"endpoint\" isn't a URL".into()),
            (
                "keyId",
                json!("x"),
                "unknown key \"keyId\"; it may have endpoint, region, bucket, prefix, \
                 accessKeyIdCredential, secretAccessKeyCredential, timeoutMs"
                    .into(),
            ),
        ];
        for url in [
            "http://s3.example",
            "ftp://127.0.0.1",
            "https://u:p@s3.example",
            "https://s3.example?x=1",
            "https://s3.example#x",
        ] {
            cases.push(("endpoint", json!(url), endpoint.into()));
        }
        for url in ["https://s3.example/a b", "https://s3.example/a%3Db"] {
            cases.push(("endpoint", json!(url), endpoint_path.into()));
        }
        cases.push(("region", json!("eu/west"), region.into()));
        for name in ["a/b", ".", ".."] {
            cases.push(("bucket", json!(name), bucket.into()));
        }
        for path in [
            json!("/photos"),
            json!("photos/"),
            json!("a/../b"),
            json!(1),
        ] {
            cases.push(("prefix", path, prefix.into()));
        }
        for number in [json!(0), json!(-1), json!(1.5), json!("9")] {
            cases.push(("timeoutMs", number, timeout.into()));
        }
        for key in [
            "endpoint",
            "region",
            "bucket",
            "accessKeyIdCredential",
            "secretAccessKeyCredential",
        ] {
            cases.push((key, json!(""), not_a_string(key)));
            cases.push((key, Value::Null, not_a_string(key)));
        }
        for (key, value, message) in cases {
            let row = row_with(key, value);
            assert_eq!(read(&row).unwrap_err(), message, "{row}");
        }
    }

    #[test]
    fn a_secret_put_where_its_name_belongs_isnt_repeated() {
        for key in ["accessKeyIdCredential", "secretAccessKeyCredential"] {
            let error = read(&row_with(key, json!("wJalr/SECRET"))).unwrap_err();
            assert!(error.contains(key), "{error}");
            assert!(!error.contains("SECRET"), "{error}");
        }
    }
}
