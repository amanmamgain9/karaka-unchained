//! Play This Life's assessment events: pushes from the always-on runtime,
//! which holds every open stream. (Play This Life:
//! `@play-this-life/assessment-events`,
//! `karaka/plugins/assessment-events/index.mjs`.)
//!
//! - The assessment save returns through this runtime: its `push`, the
//!   reward and the player's snapshot, goes straight to the owner's
//!   browser streams (`GET /karaka/browser/assessments`, behind an events
//!   credential), and is taken out before the agent reads the result
//!   (`push.rs`).
//! - With a database URL, one `LISTEN` connection relays the
//!   `assessment_work` doorbell to the worker (`GET /v1/assessment-work`,
//!   behind the app's service credential), since completions are saved
//!   elsewhere. After a reconnect the worker is woken: notifications sent
//!   meanwhile are lost (`doorbell.rs`).
//!
//! - `config.rs`: the row, and its origin check.
//! - `identity.rs`: `parseWorkerIdentity`.
//! - `push.rs`: `takePush` and the `tools/execute` listener.
//! - `streams.rs`: the open streams.
//! - `browser.rs`: the events credential.
//! - `routes.rs`: the two routes.
//! - `doorbell.rs`: the `LISTEN` connection.
//! - `plugin.rs`: the plugin.

mod browser;
mod config;
mod doorbell;
mod identity;
mod plugin;
mod push;
mod routes;
mod streams;

use std::sync::Arc;

pub use browser::{EventsVerifier, MAX_TOKEN_AGE_SECONDS};
pub use config::{AssessmentEventsConfig, KEYS, origin_of};
pub use doorbell::{CHANNEL, RETRY, ring};
pub use identity::{WorkerIdentity, parse_worker_identity};
pub use plugin::{AssessmentEventsPlugin, Lookup};
pub use push::{SAVE_TOOL, take_push};
pub use routes::{BROWSER_PATH, Routes, WORK_PATH};
pub use streams::{HEARTBEAT, STREAMS_PER_PLAYER, Streams, WORK};

/// Where its failure lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;
