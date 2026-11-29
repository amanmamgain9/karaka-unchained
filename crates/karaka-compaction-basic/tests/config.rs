//! compaction-basic's config, from dsh's `compaction-basic.spec.ts`,
//! "compact configuration and defaults" (`:309-576`).
//!
//! Not ported: the frozen-object check, and the cases a Rust type rules
//! out, a reservation of -1 or 1.5 and a window of 1.5.

use karaka_compaction_basic::{
    ResolvedConfig, Retention, Target, resolve_compact_spec, resolve_config, resolve_target_policy,
};
use serde_json::{Value, json};

const MODEL: &str = "test-model";

fn config(value: Value) -> ResolvedConfig {
    resolve_config(&value).unwrap_or_else(|error| panic!("{value}: {error}"))
}

fn target(provider: &str, model: &str) -> Target {
    Target::new(provider, model)
}

fn model() -> Target {
    target(MODEL, MODEL)
}

#[test]
fn uses_low_friction_service_wide_defaults() {
    let resolved = config(json!({}));
    assert_eq!(resolved.threshold_ratio, 0.8);
    assert_eq!(resolved.headroom_tokens, 65_536);
    assert_eq!(resolved.retention, Retention::Ratio(0.16));
    assert_eq!(resolved.summarization_provider, "");
    assert_eq!(resolved.summarization_model, "");
    assert_eq!(resolved.max_tokens, 65_536);
    assert_eq!(resolved.compaction_retries, 1);
    assert_eq!(resolved.max_overflow_retries, 1);
    assert!(resolved.model_policies.is_empty());
    assert!(resolved.auto);
    assert_eq!(resolved, ResolvedConfig::default());
}

#[test]
fn defaults_summary_generation_to_headroom_and_preserves_explicit_caps() {
    assert_eq!(
        config(json!({ "headroomTokens": 16_384 })).max_tokens,
        16_384
    );
    assert_eq!(
        config(json!({ "headroomTokens": 0, "maxTokens": 32 })).max_tokens,
        32
    );
    let policy = |value: Value| resolve_target_policy(&config(value), &model()).max_tokens;
    assert_eq!(
        policy(
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "headroomTokens": 16_384 }] })
        ),
        16_384
    );
    assert_eq!(
        policy(
            json!({ "maxTokens": 512, "modelPolicies": [{ "provider": MODEL, "model": MODEL, "headroomTokens": 0 }] })
        ),
        512
    );
    assert_eq!(
        policy(
            json!({ "maxTokens": 512, "modelPolicies": [{ "provider": MODEL, "model": MODEL, "headroomTokens": 0, "maxTokens": 32 }] })
        ),
        32
    );
}

#[test]
fn rejects_a_zero_summary_cap_inherited_from_headroom() {
    assert_eq!(
        resolve_config(&json!({ "headroomTokens": 0 })).unwrap_err(),
        "BasicCompactionConfig.maxTokens (explicit or from headroomTokens) (0) must be a positive integer"
    );
    assert_eq!(
        resolve_config(&json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "headroomTokens": 0 }] }))
            .unwrap_err(),
        "BasicCompactionConfig: modelPolicies[0].maxTokens (explicit or from headroomTokens) (0) must be a positive integer"
    );
}

#[test]
fn resolves_threshold_and_retention_overrides_independently() {
    let threshold_only = config(json!({ "thresholdRatio": 0.5 }));
    assert_eq!(threshold_only.threshold_ratio, 0.5);
    assert_eq!(threshold_only.retention, Retention::Ratio(0.16));
    let retention_only = config(json!({ "retainTokens": 70 }));
    assert_eq!(retention_only.threshold_ratio, 0.8);
    assert_eq!(retention_only.retention, Retention::Tokens(70));
}

#[test]
fn merges_exact_provider_model_policy_overrides_and_scales_ratios_per_model() {
    let resolved = config(json!({
        "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.8, "retainRatio": 0.1,
        "modelPolicies": [{
            "provider": "small-provider", "model": "shared-id",
            "thresholdRatio": 0.5, "headroomTokens": 600, "retainTokens": 120,
        }],
    }));
    let small = resolve_target_policy(&resolved, &target("small-provider", "shared-id"));
    let other = resolve_target_policy(&resolved, &target("large-provider", "shared-id"));
    let spec = resolve_compact_spec(&small, 1_000, 0).unwrap();
    assert_eq!((spec.threshold_tokens, spec.retain_tokens), (400, 120));
    let spec = resolve_compact_spec(&other, 2_000, 0).unwrap();
    assert_eq!((spec.threshold_tokens, spec.retain_tokens), (1_600, 200));

    let ratio = resolve_target_policy(
        &config(json!({
            "headroomTokens": 0, "maxTokens": 8192, "retainTokens": 200,
            "modelPolicies": [{
                "provider": "ratio-provider", "model": "ratio-model",
                "thresholdRatio": 0.6, "retainRatio": 0.2,
                "summarizationProvider": "summary-provider", "summarizationModel": "summary-model",
                "maxTokens": 512, "compactionRetries": 2, "maxOverflowRetries": 3,
            }],
        })),
        &target("ratio-provider", "ratio-model"),
    );
    let spec = resolve_compact_spec(&ratio, 2_000, 0).unwrap();
    assert_eq!((spec.threshold_tokens, spec.retain_tokens), (1_200, 400));
    assert_eq!(spec.summarization_provider, "summary-provider");
    assert_eq!(spec.summarization_model, "summary-model");
    assert_eq!(
        (
            spec.max_tokens,
            spec.compaction_retries,
            spec.max_overflow_retries
        ),
        (512, 2, 3)
    );
}

#[test]
fn reserves_the_headroom_in_each_window_and_output_cap() {
    let policy = resolve_target_policy(&config(json!({})), &model());
    for (window, output, threshold, retained) in [
        (1_048_576, 256_000, 727_040, 126_812),
        (1_000_000, 0, 800_000, 160_000),
        (1_000_000, 100_000, 800_000, 144_000),
        (1_000_000, 134_464, 800_000, 138_485),
        (1_000_000, 256_000, 678_464, 119_040),
    ] {
        let spec = resolve_compact_spec(&policy, window, output).unwrap();
        assert_eq!(
            (
                spec.context_window,
                spec.threshold_tokens,
                spec.retain_tokens
            ),
            (window, threshold, retained),
            "{window} {output}"
        );
    }
}

#[test]
fn rejects_headroom_that_exhausts_the_remaining_capacity() {
    for headroom in [500, 501] {
        let policy =
            resolve_target_policy(&config(json!({ "headroomTokens": headroom })), &model());
        let error = resolve_compact_spec(&policy, 1_000, 500).unwrap_err();
        assert_eq!(error.target_key, "test-model/test-model");
        assert_eq!(
            error.message,
            format!(
                "compaction-basic: test-model/test-model reserves 500 completion tokens and {headroom} headroom tokens of its 1000-token context window, leaving no pressure budget; reduce the effective request maxTokens or compaction headroomTokens, or configure a larger adapter model contextWindow"
            )
        );
    }
}

#[test]
fn rejects_ratio_retention_that_reaches_the_headroom_limited_threshold() {
    let policy = resolve_target_policy(&config(json!({ "headroomTokens": 420 })), &model());
    assert_eq!(
        resolve_compact_spec(&policy, 1_000, 500)
            .unwrap_err()
            .message,
        "BasicCompactionConfig: test-model/test-model retainTokens (80) must be less than threshold tokens 80"
    );
}

#[test]
fn rejects_a_reserve_that_leaves_no_message_budget() {
    let policy = resolve_target_policy(&config(json!({})), &model());
    for reserved in [1_000, 1_500] {
        assert_eq!(
            resolve_compact_spec(&policy, 1_000, reserved)
                .unwrap_err()
                .message,
            format!(
                "compaction-basic: test-model/test-model reserves {reserved} completion tokens of its 1000-token context window, leaving no message budget; configure the adapter model's contextWindow above the effective request maxTokens"
            )
        );
    }
}

#[test]
fn inherits_clears_and_replaces_the_summarization_target_as_a_pair() {
    let resolved = config(json!({
        "summarizationProvider": "default-provider", "summarizationModel": "default-model",
        "modelPolicies": [
            { "provider": "inherit-provider", "model": MODEL },
            { "provider": "clear-provider", "model": MODEL, "summarizationProvider": "", "summarizationModel": "" },
            { "provider": "replace-provider", "model": MODEL,
              "summarizationProvider": "replacement-provider", "summarizationModel": "replacement-model" },
        ],
    }));
    let pair = |provider: &str| {
        let policy = resolve_target_policy(&resolved, &target(provider, MODEL));
        (policy.summarization_provider, policy.summarization_model)
    };
    assert_eq!(
        pair("inherit-provider"),
        ("default-provider".into(), "default-model".into())
    );
    assert_eq!(pair("clear-provider"), (String::new(), String::new()));
    assert_eq!(
        pair("replace-provider"),
        ("replacement-provider".into(), "replacement-model".into())
    );
}

#[test]
fn validates_common_values_and_pressure_policy_invariants() {
    let pair = "summarizationProvider and summarizationModel must be set together as an empty or non-empty pair";
    let bad: Vec<(Value, String)> = vec![
        (json!({ "maxTokens": 0 }), "BasicCompactionConfig.maxTokens (0) must be a positive integer".into()),
        (json!({ "headroomTokens": -1 }), "BasicCompactionConfig.headroomTokens (-1) must be a non-negative integer".into()),
        (json!({ "headroomTokens": 0.5 }), "BasicCompactionConfig.headroomTokens (0.5) must be a non-negative integer".into()),
        (json!({ "headroomTokens": "65536" }), "BasicCompactionConfig.headroomTokens (65536) must be a non-negative integer".into()),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "headroomTokens": -1 }] }),
            "BasicCompactionConfig: modelPolicies[0].headroomTokens (-1) must be a non-negative integer".into(),
        ),
        (json!({ "compactionRetries": -1 }), "BasicCompactionConfig.compactionRetries (-1) must be a non-negative integer".into()),
        (json!({ "maxOverflowRetries": -1 }), "BasicCompactionConfig.maxOverflowRetries (-1) must be a non-negative integer".into()),
        (json!({ "auto": "yes" }), "BasicCompactionConfig: auto must be a boolean".into()),
        (json!({ "summarizationProvider": 1 }), "BasicCompactionConfig.summarizationProvider must be a string".into()),
        (json!({ "summarizationModel": 1 }), "BasicCompactionConfig.summarizationModel must be a string".into()),
        (json!({ "summarizationProvider": MODEL }), format!("BasicCompactionConfig: {pair}")),
        (json!({ "summarizationModel": MODEL }), format!("BasicCompactionConfig: {pair}")),
        (json!({ "summarizationProvider": "" }), format!("BasicCompactionConfig: {pair}")),
        (json!({ "summarizationModel": "" }), format!("BasicCompactionConfig: {pair}")),
        (json!({ "thresholdRatio": 0 }), "BasicCompactionConfig.thresholdRatio (0) must be a number in (0, 1]".into()),
        (json!({ "thresholdRatio": 1.1 }), "BasicCompactionConfig.thresholdRatio (1.1) must be a number in (0, 1]".into()),
        (
            json!({ "retainRatio": 0.9 }),
            "BasicCompactionConfig: retainRatio (0.9) must be less than the resolved thresholdRatio (0.8)".into(),
        ),
        (
            json!({ "thresholdRatio": 0.1 }),
            "BasicCompactionConfig: retainRatio (0.16) must be less than the resolved thresholdRatio (0.1)".into(),
        ),
        (json!({ "retainTokens": -1 }), "BasicCompactionConfig.retainTokens (-1) must be a non-negative integer".into()),
        (
            json!({ "retainRatio": 0.2, "retainTokens": 100 }),
            "BasicCompactionConfig: retainRatio and retainTokens are mutually exclusive".into(),
        ),
        (json!({ "modelPolicies": {} }), "BasicCompactionConfig: modelPolicies must be an array".into()),
        (json!({ "modelPolicies": [1] }), "BasicCompactionConfig: modelPolicies[0] must be an object".into()),
        (json!({ "modelPolicies": [null] }), "BasicCompactionConfig: modelPolicies[0] must be an object".into()),
        (json!({ "modelPolicies": [[]] }), "BasicCompactionConfig: modelPolicies[0] must be an object".into()),
        (
            json!({ "modelPolicies": [{ "provider": 1, "model": MODEL }] }),
            "BasicCompactionConfig: modelPolicies[0].provider must be a non-empty string".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": "", "model": MODEL }] }),
            "BasicCompactionConfig: modelPolicies[0].provider must be a non-empty string".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": 1 }] }),
            "BasicCompactionConfig: modelPolicies[0].model must be a non-empty string".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": "" }] }),
            "BasicCompactionConfig: modelPolicies[0].model must be a non-empty string".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "summarizationProvider": 1 }] }),
            "BasicCompactionConfig: modelPolicies[0].summarizationProvider must be a string".into(),
        ),
        (
            json!({ "summarizationProvider": "default-provider", "summarizationModel": "default-model",
                    "modelPolicies": [{ "provider": MODEL, "model": MODEL, "summarizationModel": "" }] }),
            format!("BasicCompactionConfig: modelPolicies[0]: {pair}"),
        ),
        (
            json!({ "summarizationProvider": "default-provider", "summarizationModel": "default-model",
                    "modelPolicies": [{ "provider": MODEL, "model": MODEL, "summarizationProvider": "" }] }),
            format!("BasicCompactionConfig: modelPolicies[0]: {pair}"),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "retainRatio": 0.2, "retainTokens": 100 }] }),
            "BasicCompactionConfig: modelPolicies[0]: retainRatio and retainTokens are mutually exclusive".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "thresholdRatio": 0.1 }] }),
            "BasicCompactionConfig: modelPolicies[0]: retainRatio (0.16) must be less than the resolved thresholdRatio (0.1)".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL, "retainRatio": 0.9 }] }),
            "BasicCompactionConfig: modelPolicies[0]: retainRatio (0.9) must be less than the resolved thresholdRatio (0.8)".into(),
        ),
        (
            json!({ "modelPolicies": [{ "provider": MODEL, "model": MODEL }, { "provider": MODEL, "model": MODEL }] }),
            "BasicCompactionConfig: duplicate model policy for test-model/test-model".into(),
        ),
        (
            json!({ "models": { MODEL: { "retainTokens": 10 } } }),
            "BasicCompactionConfig: unknown key \"models\"".into(),
        ),
        (json!({ "thresholdRato": 0.5 }), "BasicCompactionConfig: unknown key \"thresholdRato\"".into()),
    ];
    for (value, expected) in bad {
        assert_eq!(resolve_config(&value).unwrap_err(), expected, "{value}");
    }

    let invalid = resolve_target_policy(
        &config(
            json!({ "headroomTokens": 0, "maxTokens": 8192, "thresholdRatio": 0.5, "retainTokens": 500 }),
        ),
        &model(),
    );
    assert!(
        resolve_compact_spec(&invalid, 1_000, 0)
            .unwrap_err()
            .message
            .contains("less than threshold")
    );
    assert_eq!(
        resolve_compact_spec(&invalid, 0, 0).unwrap_err().message,
        "BasicCompactionConfig: contextWindow (0) must be a positive integer"
    );
}
