//! Replay-aware token measurement. (dsh: `@deepseek-ai/dsh-token-meter`,
//! `packages/llm/token-meter`.)
//!
//! [`TokenMeter::measure`] replays a session's log into its current request
//! pressure and priced surface, deterministically and with no model call:
//! what compaction reads to decide when, and how much, to compact. Provider
//! usage anchors a measurement only for an identical request envelope;
//! otherwise the whole request is estimated with a fixed heuristic of four
//! characters a token (`estimate.rs`).
//!
//! Three projection units serve the same accounting to clients:
//! `tokenUsage`, `contextPressure` and `contextBreakdown`
//! (`projection.rs`).
//!
//! - `estimate.rs`: the heuristic.
//! - `surface.rs`: a surface event's message, and the positional fold.
//! - `meter.rs`: the replay state and `measure`.
//! - `projection.rs`: the three units, and the shadow-price protocol.
//! - `plugin.rs`: the plugin.

mod estimate;
mod meter;
mod plugin;
mod projection;
mod surface;

pub use estimate::{
    BLOCK_OVERHEAD, CHARS_PER_TOKEN, ROLE_OVERHEAD, estimate_content, estimate_message,
    estimate_structural_block, estimate_system_message, estimate_tools_tokens, js_length,
};
pub use meter::{Baseline, TokenMeasurement, TokenMeter, TokenSurfaceNode, usage_tokens};
pub use plugin::TokenMeterPlugin;
pub use projection::{
    BreakdownClaim, ContextBreakdown, ContextBreakdownProjection, ContextBreakdownState,
    ContextPressure, ContextPressureProjection, ContextPressureState, LastSample, ShadowClaim,
    SystemNode, TokenUsageProjection, TokenUsageState, UsageBuckets,
};
pub use surface::{Placement, SurfaceEvent, surface_event};
