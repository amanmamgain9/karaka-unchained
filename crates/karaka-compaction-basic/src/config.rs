//! compaction-basic's config, checked when the row loads, and the policy
//! for one routed model, scaled to that model's window. (dsh:
//! `compaction-basic/src/config.ts` and `types.ts`.)
//!
//! The config reads as dsh's row writes it: camelCase keys, every value
//! checked in dsh's words. A target is a route and a model, as Karaka's
//! registry names them.

use std::fmt;

use serde_json::{Map, Value};

/// dsh's default pressure fraction (`config.ts:20`).
pub const DEFAULT_THRESHOLD_RATIO: f64 = 0.8;

/// dsh's default verbatim-tail fraction (`config.ts:23`).
pub const DEFAULT_RETAIN_RATIO: f64 = 0.16;

/// dsh's default headroom beyond the request's output reservation
/// (`config.ts:75`).
pub const DEFAULT_HEADROOM_TOKENS: u64 = 65_536;

/// The keys a policy has, at the top or for one model (`config.ts:26-36`).
const POLICY_KEYS: [&str; 9] = [
    "thresholdRatio",
    "headroomTokens",
    "retainRatio",
    "retainTokens",
    "summarizationProvider",
    "summarizationModel",
    "maxTokens",
    "compactionRetries",
    "maxOverflowRetries",
];

const NAME: &str = "BasicCompactionConfig";

/// How much of the recent history stays verbatim: a fraction of the
/// message budget, or a count. Exactly one. (`ResolvedRetention`.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Retention {
    Ratio(f64),
    Tokens(u64),
}

/// A route and a model, as a policy names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The route, as the model registry names it.
    pub provider: String,
    pub model: String,
}

impl Target {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }

    /// `provider/model`, as dsh keys its warnings.
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

/// One model's overrides, each field left unset to inherit.
/// (`ModelCompactPolicyConfig`.)
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPolicy {
    pub target: Target,
    pub threshold_ratio: Option<f64>,
    pub headroom_tokens: Option<u64>,
    pub retention: Option<Retention>,
    /// The summarizer's route and model, set as a pair. An empty pair
    /// clears an inherited one.
    pub summarization: Option<(String, String)>,
    pub max_tokens: Option<u64>,
    pub compaction_retries: Option<u64>,
    pub max_overflow_retries: Option<u64>,
}

/// The checked config, with each model's overrides still unmerged.
/// (`ResolvedConfig`.)
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedConfig {
    pub threshold_ratio: f64,
    pub headroom_tokens: u64,
    pub retention: Retention,
    /// Empty to summarize with the conversation's own model.
    pub summarization_provider: String,
    pub summarization_model: String,
    /// The summary call's output limit.
    pub max_tokens: u64,
    /// Further attempts while pressure stays above the threshold.
    pub compaction_retries: u64,
    /// Retries after a context overflow; 0 turns recovery off.
    pub max_overflow_retries: u64,
    pub model_policies: Vec<ModelPolicy>,
    /// Whether to compact on its own, between steps and on an overflow.
    pub auto: bool,
}

impl Default for ResolvedConfig {
    /// dsh's defaults, `resolveConfig({})`.
    fn default() -> Self {
        resolve_config(&Value::Object(Map::new())).expect("the defaults are valid")
    }
}

/// One target's policy, before it is scaled to the model's window.
/// (`ResolvedTargetPolicy`.)
#[derive(Clone, Debug, PartialEq)]
pub struct TargetPolicy {
    pub target: Target,
    pub threshold_ratio: f64,
    pub headroom_tokens: u64,
    pub retention: Retention,
    pub summarization_provider: String,
    pub summarization_model: String,
    pub max_tokens: u64,
    pub compaction_retries: u64,
    pub max_overflow_retries: u64,
}

/// One target's budgets, in tokens. (`ResolvedCompactSpec`.)
#[derive(Clone, Debug, PartialEq)]
pub struct CompactSpec {
    pub target: Target,
    /// The model's whole window. The budgets below leave out its output.
    pub context_window: u64,
    pub threshold_ratio: f64,
    /// Pressure at or above this compacts.
    pub threshold_tokens: u64,
    /// The recent history kept verbatim.
    pub retain_tokens: u64,
    pub summarization_provider: String,
    pub summarization_model: String,
    pub max_tokens: u64,
    pub compaction_retries: u64,
    pub max_overflow_retries: u64,
}

/// A policy that can't fit one target's window, keyed by the target so a
/// warning about it is given once. (`TargetPressureConfigError`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetPressureConfigError {
    /// `provider/model`.
    pub target_key: String,
    pub message: String,
}

impl fmt::Display for TargetPressureConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TargetPressureConfigError {}

/// The config in `config`, checked, with dsh's defaults filled in.
/// (`resolveConfig`, `config.ts:68-110`.)
///
/// # Errors
///
/// The first value that doesn't fit, in dsh's words.
pub fn resolve_config(config: &Value) -> Result<ResolvedConfig, String> {
    let Value::Object(map) = config else {
        return Err(format!("{NAME} must be an object"));
    };
    let mut keys: Vec<&str> = POLICY_KEYS.to_vec();
    keys.extend(["modelPolicies", "auto"]);
    check_keys(map, &keys, NAME)?;
    let fields = policy_fields(map, NAME)?;
    let auto = match map.get("auto") {
        None => true,
        Some(Value::Bool(auto)) => *auto,
        Some(_) => return Err(format!("{NAME}: auto must be a boolean")),
    };

    let headroom_tokens = fields.headroom_tokens.unwrap_or(DEFAULT_HEADROOM_TOKENS);
    let max_tokens = fields.max_tokens.unwrap_or(headroom_tokens);
    if max_tokens == 0 {
        return Err(format!(
            "{NAME}.maxTokens (explicit or from headroomTokens) (0) must be a positive integer"
        ));
    }
    let threshold_ratio = fields.threshold_ratio.unwrap_or(DEFAULT_THRESHOLD_RATIO);
    let retention = fields
        .retention
        .unwrap_or(Retention::Ratio(DEFAULT_RETAIN_RATIO));
    check_ratio_retention(threshold_ratio, retention, NAME)?;
    let mut model_policies = model_policies(map.get("modelPolicies"))?;
    for (index, policy) in model_policies.iter_mut().enumerate() {
        if policy.max_tokens.is_none() && fields.max_tokens.is_none() {
            policy.max_tokens = policy.headroom_tokens;
        }
        let effective = policy.max_tokens.unwrap_or(max_tokens);
        if effective == 0 {
            return Err(format!(
                "{NAME}: modelPolicies[{index}].maxTokens (explicit or from headroomTokens) ({effective}) must be a positive integer"
            ));
        }
        check_ratio_retention(
            policy.threshold_ratio.unwrap_or(threshold_ratio),
            policy.retention.unwrap_or(retention),
            &format!("{NAME}: modelPolicies[{index}]"),
        )?;
    }

    let (summarization_provider, summarization_model) = fields.summarization.unwrap_or_default();
    Ok(ResolvedConfig {
        threshold_ratio,
        headroom_tokens,
        retention,
        summarization_provider,
        summarization_model,
        max_tokens,
        compaction_retries: fields.compaction_retries.unwrap_or(1),
        max_overflow_retries: fields.max_overflow_retries.unwrap_or(1),
        model_policies,
        auto,
    })
}

/// `target`'s override merged over the defaults. (`resolveTargetPolicy`,
/// `config.ts:118-139`.)
pub fn resolve_target_policy(config: &ResolvedConfig, target: &Target) -> TargetPolicy {
    let found = config
        .model_policies
        .iter()
        .find(|policy| policy.target == *target);
    let (summarization_provider, summarization_model) = found
        .and_then(|policy| policy.summarization.clone())
        .unwrap_or_else(|| {
            (
                config.summarization_provider.clone(),
                config.summarization_model.clone(),
            )
        });
    TargetPolicy {
        target: target.clone(),
        threshold_ratio: found
            .and_then(|policy| policy.threshold_ratio)
            .unwrap_or(config.threshold_ratio),
        headroom_tokens: found
            .and_then(|policy| policy.headroom_tokens)
            .unwrap_or(config.headroom_tokens),
        retention: found
            .and_then(|policy| policy.retention)
            .unwrap_or(config.retention),
        summarization_provider,
        summarization_model,
        max_tokens: found
            .and_then(|policy| policy.max_tokens)
            .unwrap_or(config.max_tokens),
        compaction_retries: found
            .and_then(|policy| policy.compaction_retries)
            .unwrap_or(config.compaction_retries),
        max_overflow_retries: found
            .and_then(|policy| policy.max_overflow_retries)
            .unwrap_or(config.max_overflow_retries),
    }
}

/// `policy` scaled to a model whose window is `context_window`, whose
/// requests reserve `reserved_completion_tokens` for the answer.
/// (`resolveCompactSpec`, `config.ts:153-217`.)
///
/// The threshold is the window's fraction, capped by what is left after
/// the reservation and the headroom; retention scales the window less the
/// reservation.
///
/// # Errors
///
/// A window of 0, a reservation that leaves no budget, or retention that
/// reaches the threshold, in dsh's words.
pub fn resolve_compact_spec(
    policy: &TargetPolicy,
    context_window: u64,
    reserved_completion_tokens: u64,
) -> Result<CompactSpec, TargetPressureConfigError> {
    let target_key = policy.target.key();
    let fail = |message: String| TargetPressureConfigError {
        target_key: target_key.clone(),
        message,
    };
    if context_window == 0 {
        return Err(fail(format!(
            "{NAME}: contextWindow ({context_window}) must be a positive integer"
        )));
    }
    let Some(message_budget) = context_window
        .checked_sub(reserved_completion_tokens)
        .filter(|budget| *budget > 0)
    else {
        return Err(fail(format!(
            "compaction-basic: {target_key} reserves {reserved_completion_tokens} completion tokens \
             of its {context_window}-token context window, leaving no message budget; configure \
             the adapter model's contextWindow above the effective request maxTokens"
        )));
    };
    let Some(pressure_budget) = message_budget
        .checked_sub(policy.headroom_tokens)
        .filter(|budget| *budget > 0)
    else {
        return Err(fail(format!(
            "compaction-basic: {target_key} reserves {reserved_completion_tokens} completion tokens \
             and {} headroom tokens of its {context_window}-token context window, leaving no \
             pressure budget; reduce the effective request maxTokens or compaction headroomTokens, \
             or configure a larger adapter model contextWindow",
            policy.headroom_tokens
        )));
    };
    let threshold_tokens =
        (context_window as f64 * policy.threshold_ratio).min(pressure_budget as f64) as u64;
    let retain_tokens = match policy.retention {
        Retention::Ratio(ratio) => (message_budget as f64 * ratio) as u64,
        Retention::Tokens(tokens) => tokens,
    };
    if retain_tokens >= threshold_tokens {
        return Err(fail(format!(
            "{NAME}: {} retainTokens ({retain_tokens}) must be less than threshold tokens {threshold_tokens}",
            policy.target.key()
        )));
    }
    Ok(CompactSpec {
        target: policy.target.clone(),
        context_window,
        threshold_ratio: policy.threshold_ratio,
        threshold_tokens,
        retain_tokens,
        summarization_provider: policy.summarization_provider.clone(),
        summarization_model: policy.summarization_model.clone(),
        max_tokens: policy.max_tokens,
        compaction_retries: policy.compaction_retries,
        max_overflow_retries: policy.max_overflow_retries,
    })
}

/// The fields a policy may set, read and checked. (`validatePolicy`,
/// `config.ts:277-304`.)
struct PolicyFields {
    threshold_ratio: Option<f64>,
    headroom_tokens: Option<u64>,
    retention: Option<Retention>,
    summarization: Option<(String, String)>,
    max_tokens: Option<u64>,
    compaction_retries: Option<u64>,
    max_overflow_retries: Option<u64>,
}

fn policy_fields(map: &Map<String, Value>, name: &str) -> Result<PolicyFields, String> {
    let threshold_ratio = ratio(map, "thresholdRatio", name)?;
    let headroom_tokens = count(map, "headroomTokens", name, 0)?;
    let retain_ratio = ratio(map, "retainRatio", name)?;
    let retain_tokens = count(map, "retainTokens", name, 0)?;
    if retain_ratio.is_some() && retain_tokens.is_some() {
        return Err(format!(
            "{name}: retainRatio and retainTokens are mutually exclusive"
        ));
    }
    let max_tokens = count(map, "maxTokens", name, 1)?;
    let compaction_retries = count(map, "compactionRetries", name, 0)?;
    let max_overflow_retries = count(map, "maxOverflowRetries", name, 0)?;
    let summarization = summarization_pair(map, name)?;
    Ok(PolicyFields {
        threshold_ratio,
        headroom_tokens,
        retention: retain_tokens
            .map(Retention::Tokens)
            .or(retain_ratio.map(Retention::Ratio)),
        summarization,
        max_tokens,
        compaction_retries,
        max_overflow_retries,
    })
}

/// The summarizer's pair, both or neither, both empty or both set.
/// (`validateSummarizationPair`, `config.ts:307-327`.)
fn summarization_pair(
    map: &Map<String, Value>,
    name: &str,
) -> Result<Option<(String, String)>, String> {
    let text = |key: &str| match map.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{name}.{key} must be a string")),
    };
    let provider = text("summarizationProvider")?;
    let model = text("summarizationModel")?;
    match (provider, model) {
        (None, None) => Ok(None),
        (Some(provider), Some(model)) if provider.is_empty() == model.is_empty() => {
            Ok(Some((provider, model)))
        }
        _ => Err(format!(
            "{name}: summarizationProvider and summarizationModel must be set together \
             as an empty or non-empty pair"
        )),
    }
}

/// The model policies, each checked, none repeated.
/// (`resolveModelPolicies`, `config.ts:244-262`.)
fn model_policies(configured: Option<&Value>) -> Result<Vec<ModelPolicy>, String> {
    let rows = match configured {
        None => return Ok(Vec::new()),
        Some(Value::Array(rows)) => rows,
        Some(_) => return Err(format!("{NAME}: modelPolicies must be an array")),
    };
    let mut keys: Vec<&str> = vec!["provider", "model"];
    keys.extend(POLICY_KEYS);
    let mut policies: Vec<ModelPolicy> = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let name = format!("{NAME}: modelPolicies[{index}]");
        let Value::Object(map) = row else {
            return Err(format!("{name} must be an object"));
        };
        check_keys(map, &keys, &name)?;
        let provider = non_empty(map, "provider", &name)?;
        let model = non_empty(map, "model", &name)?;
        let fields = policy_fields(map, &name)?;
        let target = Target::new(provider, model);
        if policies.iter().any(|policy| policy.target == target) {
            return Err(format!(
                "{NAME}: duplicate model policy for {}",
                target.key()
            ));
        }
        policies.push(ModelPolicy {
            target,
            threshold_ratio: fields.threshold_ratio,
            headroom_tokens: fields.headroom_tokens,
            retention: fields.retention,
            summarization: fields.summarization,
            max_tokens: fields.max_tokens,
            compaction_retries: fields.compaction_retries,
            max_overflow_retries: fields.max_overflow_retries,
        });
    }
    Ok(policies)
}

/// Retention as a fraction must stay below the threshold's fraction.
/// (`validateRatioRetention`, `config.ts:230-241`.)
fn check_ratio_retention(
    threshold_ratio: f64,
    retention: Retention,
    name: &str,
) -> Result<(), String> {
    match retention {
        Retention::Ratio(ratio) if ratio >= threshold_ratio => Err(format!(
            "{name}: retainRatio ({ratio}) must be less than the resolved thresholdRatio ({threshold_ratio})"
        )),
        _ => Ok(()),
    }
}

/// Stale or misspelled keys, refused before defaults hide them.
/// (`validateKeys`, `config.ts:330-334`.)
fn check_keys(map: &Map<String, Value>, keys: &[&str], name: &str) -> Result<(), String> {
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(key) => Err(format!("{name}: unknown key \"{key}\"")),
        None => Ok(()),
    }
}

fn non_empty(map: &Map<String, Value>, key: &str, name: &str) -> Result<String, String> {
    match map.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(format!("{name}.{key} must be a non-empty string")),
    }
}

/// A whole number of at least `min` (0 or 1), as dsh's
/// `assertNonNegativeInteger` and `assertPositiveInteger` check it.
fn count(map: &Map<String, Value>, key: &str, name: &str, min: u64) -> Result<Option<u64>, String> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    let whole = value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.fract() == 0.0 && *number >= 0.0 && *number < 2f64.powi(53))
            .map(|number| number as u64)
    });
    match whole {
        Some(number) if number >= min => Ok(Some(number)),
        _ => Err(format!(
            "{name}.{key} ({}) must be a {}",
            js_string(value),
            if min == 0 {
                "non-negative integer"
            } else {
                "positive integer"
            }
        )),
    }
}

/// A number in (0, 1]. (`assertRatio`, `config.ts:358-362`.)
fn ratio(map: &Map<String, Value>, key: &str, name: &str) -> Result<Option<f64>, String> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    match value.as_f64() {
        Some(number) if number.is_finite() && number > 0.0 && number <= 1.0 => Ok(Some(number)),
        _ => Err(format!(
            "{name}.{key} ({}) must be a number in (0, 1]",
            js_string(value)
        )),
    }
}

/// `value` as JavaScript's `String(value)` writes it, for dsh's messages.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() => float.to_string(),
            _ => number.to_string(),
        },
        Value::Bool(flag) => flag.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}
