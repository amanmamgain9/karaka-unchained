//! A database of each test's own, in the throwaway Postgres that
//! `KARAKA_TEST_POSTGRES_URL` names, and a TLS proxy in front of it.
//!
//! The variable holds that server's administrator URL; nothing else ever
//! names it. Without it, the tests that need a database say they were
//! skipped and pass. Each test makes a schema with Play This Life's
//! tables and a restricted login with the grants `provision` gives, and
//! drops both when it ends, even when it fails.
//!
//! The binary's tests use this file too.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use karaka_session_postgres::{ConnectOptions, Tls};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};

/// The variable naming the server.
pub const ENV: &str = "KARAKA_TEST_POSTGRES_URL";

/// The administrator URL, or `None` after saying the test was skipped.
pub fn admin_url(test: &str) -> Option<String> {
    match std::env::var(ENV) {
        Ok(url) if !url.is_empty() => Some(url),
        _ => {
            eprintln!("skipped {test}: set {ENV} to a throwaway Postgres's admin URL to run it");
            None
        }
    }
}

/// `url` signed in as `user` with `password` instead.
pub fn with_login(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("a URL with an authority");
    let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    format!("{scheme}://{user}:{password}@{rest}")
}

/// `url` with its host and port replaced by `address`.
pub fn with_address(url: &str, address: SocketAddr) -> String {
    let (scheme, rest) = url.split_once("://").expect("a URL with an authority");
    let (userinfo, rest) = rest.rsplit_once('@').map_or(("", rest), |(u, r)| (u, r));
    let path = rest.find('/').map_or("", |at| &rest[at..]);
    let at = if userinfo.is_empty() { "" } else { "@" };
    format!("{scheme}://{userinfo}{at}{address}{path}")
}

/// The server's address, from its URL.
pub fn server_address(url: &str) -> SocketAddr {
    let rest = url.split_once("://").unwrap().1;
    let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let host = rest.split(['/', '?']).next().unwrap();
    let host = host.replace("localhost", "127.0.0.1");
    host.parse().expect("a loopback host and port")
}

/// Connects as the administrator.
pub async fn admin(url: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .expect("the test server is reachable");
    tokio::spawn(connection);
    client
}

/// One test's schema and login.
pub struct TestDb {
    pub admin_url: String,
    pub admin: Client,
    pub schema: String,
    pub prefix: String,
    pub role: String,
    pub password: String,
}

impl TestDb {
    /// A fresh schema `kt_<name>_…` with the tables, and a login
    /// `kr_<name>_…` granted them as `provision` grants them.
    pub async fn new(admin_url: &str, name: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let unique = format!("{name}_{}_{n}", std::process::id());
        let schema = format!("kt_{unique}");
        let role = format!("kr_{unique}");
        assert!(schema.len() <= 40, "{schema} is too long for an identifier");
        let prefix = "karaka".to_owned();
        let password = format!("test{n}x{}", std::process::id());
        let admin = admin(admin_url).await;
        let tables = include_str!("../fixtures/tables.sql")
            .replace("{schema}", &schema)
            .replace("{prefix}", &prefix)
            .replace("{role}", &role);
        admin
            .batch_execute(&format!(
                "create schema {schema};\n{tables}\n\
                 create role {role} login password '{password}' noinherit nosuperuser \
                 nocreatedb nocreaterole noreplication nobypassrls;\n\
                 grant usage on schema {schema} to {role};\n\
                 grant select, insert on {schema}.{prefix}_sessions, {schema}.{prefix}_events to {role};\n\
                 grant update(next_seq, revision) on {schema}.{prefix}_sessions to {role};"
            ))
            .await
            .expect("the test schema is made");
        Self {
            admin_url: admin_url.to_owned(),
            admin,
            schema,
            prefix,
            role,
            password,
        }
    }

    /// The restricted login's URL.
    pub fn url(&self) -> String {
        with_login(&self.admin_url, &self.role, &self.password)
    }

    /// What the store connects with: this schema and login, TLS off, as
    /// loopback allows.
    pub fn options(&self) -> ConnectOptions {
        ConnectOptions {
            url: self.url(),
            schema: self.schema.clone(),
            prefix: self.prefix.clone(),
            role: self.role.clone(),
            tls: Tls::Off,
        }
    }

    /// A table's name, qualified.
    pub fn table(&self, name: &str) -> String {
        format!("{}.{}_{name}", self.schema, self.prefix)
    }

    /// Runs `sql` as the administrator.
    pub async fn sql(&self, sql: &str) {
        self.admin
            .batch_execute(sql)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
    }

    /// The rows of `sql`, as the administrator, every column as text.
    pub async fn texts(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let rows = self
            .admin
            .query(sql, &[])
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
        rows.iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| row.get::<_, Option<String>>(i))
                    .collect()
            })
            .collect()
    }

    /// Ends every connection of the restricted login.
    pub async fn disconnect_runtime(&self) {
        self.sql(&format!(
            "select pg_terminate_backend(pid) from pg_stat_activity where usename = '{}'",
            self.role
        ))
        .await;
    }
}

impl Drop for TestDb {
    /// Drops the schema and the login, on a thread of its own, so it runs
    /// whether the test passed or panicked.
    fn drop(&mut self) {
        let url = self.admin_url.clone();
        let (schema, role) = (self.schema.clone(), self.role.clone());
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let admin = admin(&url).await;
                    let _ = admin
                        .batch_execute(&format!(
                            "select pg_terminate_backend(pid) from pg_stat_activity where usename = '{role}';\n\
                             drop schema if exists {schema} cascade;\n\
                             drop role if exists {role};"
                        ))
                        .await;
                });
        });
        let _ = cleanup.join();
    }
}

/// A TLS front for the server, as a hosted Postgres has: it answers the
/// client's SSLRequest, does the handshake with a certificate for
/// `localhost` and `127.0.0.1` from a CA of its own, then relays to the
/// server in the clear. The keys are made with `openssl` in a temporary
/// directory and never kept.
pub struct TlsProxy {
    pub address: SocketAddr,
    /// The CA's certificate, as PEM.
    pub ca: String,
    pub dir: PathBuf,
    task: JoinHandle<()>,
}

impl TlsProxy {
    /// `None` when `openssl` isn't there to make the keys.
    pub async fn start(server: SocketAddr) -> Option<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("karaka-pg-tls-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("leaf.ext"),
            "subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n",
        )
        .unwrap();
        let steps: [&[&str]; 3] = [
            &[
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-keyout",
                "ca.key",
                "-out",
                "ca.pem",
                "-subj",
                "/CN=karaka-test-ca",
                "-days",
                "1",
            ],
            &[
                "req",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-keyout",
                "leaf.key",
                "-out",
                "leaf.csr",
                "-subj",
                "/CN=localhost",
            ],
            &[
                "x509",
                "-req",
                "-in",
                "leaf.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-out",
                "leaf.pem",
                "-days",
                "1",
                "-extfile",
                "leaf.ext",
            ],
        ];
        for args in steps {
            let made = Command::new("openssl")
                .args(args)
                .current_dir(&dir)
                .output()
                .ok()?;
            assert!(made.status.success(), "openssl {args:?}: {made:?}");
        }
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let chain = vec![CertificateDer::from_pem_file(dir.join("leaf.pem")).unwrap()];
        let key = PrivateKeyDer::from_pem_file(dir.join("leaf.key")).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(relay(client, acceptor, server));
            }
        });
        let ca = std::fs::read_to_string(dir.join("ca.pem")).unwrap();
        // The private keys go now; the CA certificate stays for tests that
        // name a CA file.
        for file in ["ca.key", "leaf.key", "leaf.csr", "ca.srl"] {
            let _ = std::fs::remove_file(dir.join(file));
        }
        Some(Self {
            address,
            ca,
            dir,
            task,
        })
    }
}

impl Drop for TlsProxy {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One client: the SSLRequest answered, TLS accepted, then relayed.
async fn relay(mut client: TcpStream, acceptor: tokio_rustls::TlsAcceptor, server: SocketAddr) {
    let mut request = [0u8; 8];
    if client.read_exact(&mut request).await.is_err() {
        return;
    }
    // Length 8, then the SSLRequest code, 80877103.
    if request != [0, 0, 0, 8, 4, 210, 22, 47] {
        return;
    }
    if client.write_all(b"S").await.is_err() {
        return;
    }
    let Ok(mut tls) = acceptor.accept(client).await else {
        return;
    };
    let Ok(mut upstream) = TcpStream::connect(server).await else {
        return;
    };
    let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
}
