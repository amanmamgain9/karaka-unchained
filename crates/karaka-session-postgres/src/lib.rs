//! A session persistence backend: Play This Life's session headers and
//! append-only event logs, in Postgres. (Play This Life:
//! `@play-this-life/session-postgres`, `karaka/plugins/session-postgres`,
//! over dsh's `@deepseek-ai/dsh-session-persistence` 0.2.1-rc.2.)
//!
//! # Tables
//!
//! Two tables, made by Play This Life's migrations, never by the runtime:
//!
//! ```text
//! <schema>.<prefix>_sessions  id, header json, inherited_event_count,
//!                             incarnation uuid, next_seq, revision
//! <schema>.<prefix>_events    session_id, seq, event json
//! ```
//!
//! The runtime signs in as a restricted login (`karaka_runtime`), which may
//! read and insert both and move a session's `next_seq` and `revision`,
//! and nothing else. [`provision`] makes that login.
//!
//! # Ownership
//!
//! One runtime owns the store, by holding
//! `pg_try_advisory_lock(hashtextextended('<schema>.<prefix>_sessions', 0))`
//! on its one connection. A runtime started while another runs connects,
//! checks, finishes starting, and polls for the lock every 250 ms; its
//! storage work waits until the first stops. That is how a deploy hands
//! over, Node's runtime and this one alike, since both take the same lock.
//! A lost connection loses the lock, so every later operation fails until
//! the runtime restarts.
//!
//! # Transactions
//!
//! Every operation is one repeatable-read transaction, run in turn. An
//! append checks the row's header and cursor `for update`, inserts the
//! batch in chunks of 1000, and moves the cursor, all in one commit.
//! Reads check that the stored seqs run on without a gap.
//!
//! - `address.rs`: the URL and identifier checks, and the revision source.
//! - `config.rs`: the row's config, and what it reads from the environment.
//! - `tls.rs`: verified TLS on rustls.
//! - `json.rs`: the `json` columns, and Node's key order.
//! - `store.rs`: the connection, the lock and the transactions.
//! - `persistence.rs`: dsh's persistence and handle contract.
//! - `plugin.rs`: the plugin.
//! - `provision.rs`: making the restricted login.
//! - `connection.rs`: a connection of its own, under the same rules, for
//!   other plugins.

mod address;
mod config;
pub mod connection;
mod json;
mod persistence;
mod plugin;
pub mod provision;
mod store;
mod tls;

use std::sync::Arc;

pub use config::{ConnectOptions, PostgresConfig, Tls};
pub use persistence::{PostgresSessionHandle, PostgresSessionPersistence};
pub use plugin::PostgresSessionsPlugin;

/// Where the store's log lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;
