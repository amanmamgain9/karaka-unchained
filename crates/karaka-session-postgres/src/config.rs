//! The plugin's config, and what it reads from the environment at start.
//! (Play This Life: `karaka/plugins/session-postgres/index.mjs`, the
//! `PostgresSessionPersistence` constructor.)

use std::path::PathBuf;

use serde_json::{Map, Value};

/// A `session-postgres` row's config, as Play This Life's
/// `karaka.cordis.yml` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostgresConfig {
    /// The variable holding the connection URL. (`urlEnvironment`,
    /// `KARAKA_DATABASE_URL` by default.)
    pub url_environment: String,
    /// The variable holding the server's CA as PEM, with `\n` written out
    /// as two characters where a newline can't be. (`caEnvironment`,
    /// `KARAKA_DATABASE_SSL_CA` by default.) It wins over `ca_file`.
    pub ca_environment: String,
    /// A file holding the CA as PEM. (`caFile`.)
    pub ca_file: Option<PathBuf>,
    /// (`schema`, `public` by default.)
    pub schema: String,
    /// The tables are `<prefix>_sessions` and `<prefix>_events`.
    /// (`prefix`, `karaka` by default.)
    pub prefix: String,
    /// The restricted login the URL must sign in as. (`role`,
    /// `karaka_runtime` by default.)
    pub role: String,
    /// `false` turns TLS off, which only a loopback host may do. (`ssl`.)
    pub ssl: bool,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            url_environment: "KARAKA_DATABASE_URL".into(),
            ca_environment: "KARAKA_DATABASE_SSL_CA".into(),
            ca_file: None,
            schema: "public".into(),
            prefix: "karaka".into(),
            role: "karaka_runtime".into(),
            ssl: true,
        }
    }
}

/// The keys a row's config may have.
const KEYS: [&str; 7] = [
    "urlEnvironment",
    "caEnvironment",
    "caFile",
    "schema",
    "prefix",
    "role",
    "ssl",
];

impl PostgresConfig {
    /// Reads a row's `config`; `at` says where it is in errors.
    ///
    /// The plugin takes `ssl: false` to turn TLS off and anything else to
    /// keep it; here it must be a boolean. A key the plugin doesn't read is
    /// refused, as every row's are.
    pub fn from_json(config: &Value, at: &str) -> Result<Self, String> {
        let empty = Map::new();
        let map = match config {
            Value::Null => &empty,
            Value::Object(map) => map,
            _ => return Err(format!("{at}: \"config\" must be a mapping")),
        };
        if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
            return Err(format!(
                "{at}: unknown key \"{key}\"; it may have {}",
                KEYS.join(", ")
            ));
        }
        let string = |key: &str| match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("{at}: \"{key}\" must be a string")),
        };
        let mut parsed = Self::default();
        if let Some(name) = string("urlEnvironment")? {
            parsed.url_environment = name;
        }
        if let Some(name) = string("caEnvironment")? {
            parsed.ca_environment = name;
        }
        parsed.ca_file = string("caFile")?.map(PathBuf::from);
        if let Some(schema) = string("schema")? {
            parsed.schema = schema;
        }
        if let Some(prefix) = string("prefix")? {
            parsed.prefix = prefix;
        }
        if let Some(role) = string("role")? {
            parsed.role = role;
        }
        match map.get("ssl") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(ssl)) => parsed.ssl = *ssl,
            Some(_) => return Err(format!("{at}: \"ssl\" must be true or false")),
        }
        Ok(parsed)
    }

    /// What the store connects with, from the environment `lookup` reads:
    /// the URL, and the CA from its variable or, without one, its file,
    /// with each `\n` written out turned back into a newline.
    ///
    /// # Errors
    ///
    /// No URL, in the plugin's words, or a CA file that doesn't read.
    pub fn connect_options(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<ConnectOptions, String> {
        let url = lookup(&self.url_environment)
            .filter(|url| !url.is_empty())
            .ok_or("The Karaka Postgres connection is not configured.")?;
        // Read even when TLS is off, as the plugin reads it.
        let ca = match lookup(&self.ca_environment) {
            Some(ca) => Some(ca),
            None => match &self.ca_file {
                Some(path) => Some(std::fs::read_to_string(path).map_err(|error| {
                    format!(
                        "couldn't read the Postgres CA file {}: {error}",
                        path.display()
                    )
                })?),
                None => None,
            },
        };
        // An empty CA is none, so the system's roots are used.
        let ca = ca
            .filter(|ca| !ca.is_empty())
            .map(|ca| ca.replace("\\n", "\n"));
        Ok(ConnectOptions {
            url,
            schema: self.schema.clone(),
            prefix: self.prefix.clone(),
            role: self.role.clone(),
            tls: if self.ssl {
                Tls::Verified { ca }
            } else {
                Tls::Off
            },
        })
    }
}

/// Everything the store needs to connect.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectOptions {
    /// The connection URL, which holds the password.
    pub url: String,
    pub schema: String,
    pub prefix: String,
    pub role: String,
    pub tls: Tls,
}

impl std::fmt::Debug for ConnectOptions {
    // The URL holds the password, so it is never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("schema", &self.schema)
            .field("prefix", &self.prefix)
            .field("role", &self.role)
            .field("tls", &self.tls)
            .finish_non_exhaustive()
    }
}

/// How the connection is secured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tls {
    /// No TLS; only for a loopback host. (`ssl: false`.)
    Off,
    /// TLS, with the server's certificate verified against `ca`, the
    /// PEM certificates given, or the system's roots without one. (The
    /// plugin's `{ rejectUnauthorized: true, ca }`.)
    Verified { ca: Option<String> },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_row_takes_the_plugins_keys_and_defaults() {
        let config = PostgresConfig::from_json(
            &json!({ "urlEnvironment": "DB", "caFile": "/ca.pem", "schema": "app", "ssl": false }),
            "row",
        )
        .unwrap();
        assert_eq!(config.url_environment, "DB");
        assert_eq!(config.ca_environment, "KARAKA_DATABASE_SSL_CA");
        assert_eq!(config.ca_file, Some(PathBuf::from("/ca.pem")));
        assert_eq!(
            (config.schema.as_str(), config.prefix.as_str()),
            ("app", "karaka")
        );
        assert_eq!(config.role, "karaka_runtime");
        assert!(!config.ssl);
        assert_eq!(
            PostgresConfig::from_json(&Value::Null, "row").unwrap(),
            PostgresConfig::default()
        );
        assert_eq!(
            PostgresConfig::from_json(&json!({ "host": "x" }), "row").unwrap_err(),
            "row: unknown key \"host\"; it may have urlEnvironment, caEnvironment, caFile, schema, prefix, role, ssl"
        );
        assert_eq!(
            PostgresConfig::from_json(&json!({ "ssl": "no" }), "row").unwrap_err(),
            "row: \"ssl\" must be true or false"
        );
    }

    #[test]
    fn the_url_and_ca_come_from_the_environment() {
        let config = PostgresConfig::default();
        assert_eq!(
            config.connect_options(|_| None).unwrap_err(),
            "The Karaka Postgres connection is not configured."
        );
        let options = config
            .connect_options(|name| match name {
                "KARAKA_DATABASE_URL" => Some("postgres://h/d".into()),
                "KARAKA_DATABASE_SSL_CA" => Some("-----BEGIN\\nabc\\n-----END".into()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            options.tls,
            Tls::Verified {
                ca: Some("-----BEGIN\nabc\n-----END".into())
            }
        );
        // The URL holds the password, so it never shows.
        assert!(!format!("{options:?}").contains("postgres://"));

        let dir = std::env::temp_dir().join(format!("karaka-pg-ca-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ca.pem");
        std::fs::write(&file, "from the file").unwrap();
        let config = PostgresConfig {
            ca_file: Some(file),
            ssl: false,
            ..PostgresConfig::default()
        };
        let url = |name: &str| (name == "KARAKA_DATABASE_URL").then(|| "postgres://h/d".to_owned());
        // Read even with TLS off, as the plugin reads it; then unused.
        assert_eq!(config.connect_options(url).unwrap().tls, Tls::Off);
        let config = PostgresConfig {
            ssl: true,
            ..config
        };
        assert_eq!(
            config.connect_options(url).unwrap().tls,
            Tls::Verified {
                ca: Some("from the file".into())
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            config
                .connect_options(url)
                .unwrap_err()
                .starts_with("couldn't read the Postgres CA file")
        );
    }
}
