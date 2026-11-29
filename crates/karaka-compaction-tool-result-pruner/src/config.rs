//! The pruner's budgets, checked when the row loads. (dsh:
//! `compaction-tool-result-pruner/src/config.ts` and `types.ts`.)

use serde_json::{Map, Value};

/// What takes the place of every removed middle (`config.ts:7`).
pub const PRUNE_MARKER: &str = "\n\n[... tool result middle pruned ...]\n\n";

/// The pruner's budgets, in Unicode code points. (`ResolvedConfig`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedConfig {
    /// A result whose text is longer than this is pruned.
    pub threshold_chars: u64,
    /// The most leading text kept.
    pub head_chars: u64,
    /// The most trailing text kept.
    pub tail_chars: u64,
}

/// dsh's defaults, for coding-agent tool output (`config.ts:10-14`), which
/// its base bundle also writes out (`bundle/base/cordis.patch.yml:424-429`).
pub const DEFAULTS: ResolvedConfig = ResolvedConfig {
    threshold_chars: 8192,
    head_chars: 4096,
    tail_chars: 1024,
};

impl Default for ResolvedConfig {
    fn default() -> Self {
        DEFAULTS
    }
}

/// `text`'s length in Unicode code points, never splitting a surrogate
/// pair. (`codePointLength`.)
pub fn code_point_length(text: &str) -> u64 {
    text.chars().count() as u64
}

/// The budgets in `config`, checked, with dsh's defaults filled in.
/// (`resolveConfig`, `config.ts:34-63`.)
///
/// # Errors
///
/// An unknown key, a value that isn't a whole number in range, or a head,
/// marker and tail longer than the threshold, in dsh's words.
pub fn resolve_config(config: &Value) -> Result<ResolvedConfig, String> {
    let Value::Object(map) = config else {
        return Err("ToolResultPruneConfig must be an object".into());
    };
    if let Some(key) = map
        .keys()
        .find(|key| !["thresholdChars", "headChars", "tailChars"].contains(&key.as_str()))
    {
        return Err(format!(
            "ToolResultPruneConfig: unknown key \"{key}\" (allowed: thresholdChars, headChars, tailChars)"
        ));
    }
    let resolved = ResolvedConfig {
        threshold_chars: count(map, "thresholdChars", DEFAULTS.threshold_chars, 1)?,
        head_chars: count(map, "headChars", DEFAULTS.head_chars, 0)?,
        tail_chars: count(map, "tailChars", DEFAULTS.tail_chars, 0)?,
    };
    let emitted = resolved.head_chars + code_point_length(PRUNE_MARKER) + resolved.tail_chars;
    if emitted > resolved.threshold_chars {
        return Err(format!(
            "ToolResultPruneConfig: headChars + marker + tailChars ({emitted}) must be at most thresholdChars ({})",
            resolved.threshold_chars
        ));
    }
    Ok(resolved)
}

/// A whole number of at least `min`, as `assertPositiveInteger` (1) and
/// `assertNonNegativeInteger` (0) check it, in dsh's words.
fn count(map: &Map<String, Value>, key: &str, default: u64, min: u64) -> Result<u64, String> {
    let Some(value) = map.get(key) else {
        return Ok(default);
    };
    let whole = value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.fract() == 0.0 && *number >= 0.0 && *number < 2f64.powi(53))
            .map(|number| number as u64)
    });
    match whole {
        Some(number) if number >= min => Ok(number),
        _ => Err(format!(
            "ToolResultPruneConfig: {key} ({}) must be a {}",
            match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            if min == 0 {
                "non-negative integer"
            } else {
                "positive integer"
            }
        )),
    }
}
