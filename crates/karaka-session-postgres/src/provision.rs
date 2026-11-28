//! Making Karaka's restricted login, once, with the database owner's URL.
//! (Play This Life: `karaka/plugins/session-postgres/provision.mjs`.)
//!
//! It makes `karaka_runtime` with a generated password, grants it the two
//! tables in `public` and nothing else, and writes the login's URL to a
//! new private file. The password goes only to that file: nothing here
//! prints it, and an error says only its database code or what failed.
//! The file is written before the role, so a commit whose outcome is
//! unknown still leaves the credential to recover with.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use ring::rand::{SecureRandom, SystemRandom};
use tokio_postgres::Client;
use tokio_postgres::config::SslMode;

use crate::address::Address;
use crate::store::describe;
use crate::tls::{MakeRustls, client_config};

/// The login it makes, which the plugin signs in as by default.
pub const ROLE: &str = "karaka_runtime";

/// Why provisioning stopped.
#[derive(Debug)]
pub enum ProvisionError {
    /// The database refused, with this SQLSTATE code. Its message isn't
    /// kept, as the plugin prints only the code.
    Database { code: String },
    /// Anything else, said as it is.
    Other(String),
}

impl std::fmt::Display for ProvisionError {
    /// What `provision.mjs` prints after its first line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database { code } => write!(f, "Database error code: {code}"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ProvisionError {}

impl From<tokio_postgres::Error> for ProvisionError {
    fn from(error: tokio_postgres::Error) -> Self {
        match error.as_db_error() {
            Some(db) => Self::Database {
                code: db.code().code().to_owned(),
            },
            None => Self::Other(describe(&error)),
        }
    }
}

/// The owner's URL, read, before anything connects.
pub struct Provision {
    url: String,
    address: Address,
    ca: Option<String>,
}

impl Provision {
    /// `database_url`, the owner's, with the server's CA as PEM when one
    /// is given. The connection is always verified TLS, as the plugin's.
    ///
    /// # Errors
    ///
    /// A URL that doesn't read.
    pub fn new(database_url: &str, ca: Option<String>) -> Result<Self, String> {
        Ok(Self {
            url: database_url.to_owned(),
            address: Address::parse(database_url)?,
            ca: ca.filter(|ca| !ca.is_empty()),
        })
    }

    /// Makes the login, writing its URL to `destination`, a file that
    /// must not exist yet, readable only by its owner.
    ///
    /// # Errors
    ///
    /// The login exists already, the file can't be made, the database
    /// refuses, or the grants would let the login see more than the two
    /// tables.
    pub async fn run(&self, destination: &Path) -> Result<(), ProvisionError> {
        let tls = client_config(self.ca.as_deref()).map_err(ProvisionError::Other)?;
        let mut config: tokio_postgres::Config = self.url.parse()?;
        config.ssl_mode(SslMode::Require);
        let (client, connection) = config.connect(MakeRustls::new(tls)).await?;
        let connection = tokio::spawn(connection);
        let result = self.provision(&client, destination).await;
        drop(client);
        let _ = connection.await;
        result
    }

    async fn provision(&self, client: &Client, destination: &Path) -> Result<(), ProvisionError> {
        let existing = client
            .query_typed(
                "select 1 from pg_roles where rolname = 'karaka_runtime'",
                &[],
            )
            .await?;
        if !existing.is_empty() {
            return Err(ProvisionError::Other(
                "The Karaka login already exists; this command does not rotate credentials.".into(),
            ));
        }
        let mut bytes = [0u8; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| ProvisionError::Other("couldn't generate a password".into()))?;
        let password: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        // Supabase session-pooler user names carry the project reference
        // after the role.
        let suffix = self
            .address
            .username
            .strip_prefix("postgres.")
            .map(|reference| format!(".{reference}"))
            .unwrap_or_default();
        let url = self
            .address
            .with_login(&format!("{ROLE}{suffix}"), &password);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(destination)
            .map_err(|error| {
                ProvisionError::Other(format!(
                    "couldn't create {}: {error}",
                    destination.display()
                ))
            })?;
        file.write_all(format!("KARAKA_DATABASE_URL={url}\n").as_bytes())
            .map_err(|error| {
                ProvisionError::Other(format!("couldn't write {}: {error}", destination.display()))
            })?;
        drop(file);

        client.batch_execute("begin").await?;
        let granted = grant(client, &password).await;
        match granted {
            Ok(()) => {
                client.batch_execute("commit").await?;
                Ok(())
            }
            Err(error) => {
                let _ = client.batch_execute("rollback").await;
                Err(error)
            }
        }
    }
}

/// The login and its grants, in the transaction. (provision.mjs: its
/// `sql.begin`.)
async fn grant(client: &Client, password: &str) -> Result<(), ProvisionError> {
    // The password is generated hex, never SQL a caller gave. Each runtime
    // holds the session store and the assessment doorbell's LISTEN; a hot
    // swap runs two runtimes, and the pooler keeps the old one's
    // connections for a while: hence 6.
    client
        .batch_execute(&format!(
            "CREATE ROLE karaka_runtime LOGIN PASSWORD '{password}' NOINHERIT NOSUPERUSER \
             NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS CONNECTION LIMIT 6"
        ))
        .await?;
    client
        .batch_execute("grant usage on schema public to karaka_runtime")
        .await?;
    client
        .batch_execute(
            "grant select, insert on public.karaka_sessions, public.karaka_events to karaka_runtime",
        )
        .await?;
    client
        .batch_execute(
            "grant update(next_seq, revision) on public.karaka_sessions to karaka_runtime",
        )
        .await?;
    let unexpected = client
        .query_typed(
            "select tablename from pg_tables where schemaname = 'public' \
             and tablename not in ('karaka_sessions', 'karaka_events') \
             and has_table_privilege('karaka_runtime', format('%I.%I', schemaname, tablename), \
             'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')",
            &[],
        )
        .await?;
    if !unexpected.is_empty() {
        return Err(ProvisionError::Other(
            "Inherited privileges would expose unrelated tables.".into(),
        ));
    }
    let schema = client
        .query_typed(
            "select has_schema_privilege('karaka_runtime', 'public', 'CREATE') as can_create",
            &[],
        )
        .await?;
    if schema.first().is_some_and(|row| row.get::<_, bool>(0)) {
        return Err(ProvisionError::Other(
            "The public schema permits unrelated table creation.".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_a_code_or_a_message_never_more() {
        assert_eq!(
            ProvisionError::Database {
                code: "42501".into()
            }
            .to_string(),
            "Database error code: 42501"
        );
        assert!(Provision::new("not a url", None).is_err());
    }
}
