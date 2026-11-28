//! Play This Life's application run policy: bounds on what an
//! application's sessions may do, and delivery of what they cost. (Play
//! This Life: `@play-this-life/application-run-policy`,
//! `karaka/plugins/application-run-policy`.)
//!
//! For the sessions the configured application owns:
//!
//! - **Tool calls** of the application's tools must be the ones the log
//!   recorded in the open turn, each run once (`decision.rs`, the guard in
//!   `policy.rs`).
//! - **Steps:** a turn may start at most `maxSteps`; the next is rejected,
//!   and the turn ends as `blocked`.
//! - **Time:** a turn may work for `maxDurationMs`, the clock stopped while
//!   a person answers a question or an approval; then it is cancelled,
//!   `Application run time limit reached.`
//! - **Usage:** each assistant message's usage is posted to `usageUrl`
//!   beside the next step, at every flush of the session, and at the end
//!   of the turn, retried every 5 s until the endpoint takes it
//!   (`outbox.rs`). The records carry accounting and identity, never
//!   content.
//!
//! - `config.rs`: the row's config, and its checks.
//! - `decision.rs`: `toolDecision` and `usageRecords`.
//! - `outbox.rs`: the usage outbox.
//! - `policy.rs`: the hooks.
//! - `plugin.rs`: the plugin.

mod config;
mod decision;
mod outbox;
mod plugin;
mod policy;

use std::sync::Arc;

pub use config::{KEYS, RunPolicyConfig};
pub use decision::{
    DECISION_TYPES, Decision, USAGE_TYPES, events_json, tool_decision, usage_records,
};
pub use plugin::RunPolicyPlugin;
pub use policy::{RETRY, RunPolicy, TIME_LIMIT};

/// Where the policy's failure lines go.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// JavaScript's `Number.MAX_SAFE_INTEGER`, the limit the config's numbers
/// keep to.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
