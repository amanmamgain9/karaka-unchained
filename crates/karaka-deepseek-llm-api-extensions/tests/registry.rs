//! The registry, from dsh's `deepseek-llm-api-extensions/tests/
//! registry.spec.ts`, and the merge from `llm-deepseek/tests/
//! extensions.spec.ts`.
//!
//! Not ported: the cancellation cases (`:147`, `:167`), since preparation
//! is synchronous here; releasing a field with its fiber (plugins never
//! unload); and the serialization-failure cases (`extensions.spec.ts:146-195`),
//! since a `serde_json::Value` always serializes.

use std::sync::{Arc, Mutex};

use karaka_deepseek_llm_api_extensions::{
    DeepSeekLlmApiExtensions, ExtensionProvider, ExtensionRequest, PreparedExtension, merge,
};
use serde_json::{Value, json};

/// A provider with a fixed answer, counting its commits.
struct Fixed {
    answer: Result<Option<Value>, String>,
    accepts: Arc<Mutex<Vec<String>>>,
    fails: Option<String>,
    name: &'static str,
}

impl ExtensionProvider for Fixed {
    fn prepare(&self, _: &ExtensionRequest<'_>) -> Result<Option<PreparedExtension>, String> {
        let accepts = Arc::clone(&self.accepts);
        let fails = self.fails.clone();
        let name = self.name;
        Ok(self.answer.clone()?.map(|value| PreparedExtension {
            value,
            accept: Some(Box::new(move || {
                accepts.lock().unwrap().push(name.into());
                fails.map_or(Ok(()), Err)
            })),
        }))
    }
}

fn fixed(
    name: &'static str,
    answer: Result<Option<Value>, String>,
    accepts: &Arc<Mutex<Vec<String>>>,
    fails: Option<&str>,
) -> Arc<dyn ExtensionProvider> {
    Arc::new(Fixed {
        answer,
        accepts: Arc::clone(accepts),
        fails: fails.map(str::to_owned),
        name,
    })
}

fn request(body: &Value) -> ExtensionRequest<'_> {
    ExtensionRequest {
        body,
        session_id: Some("s"),
        purpose: None,
    }
}

/// dsh: "prepares detached fields and accepts every provider exactly once"
/// (`:27`), and "reports a single acceptance failure verbatim and omits an
/// undefined contribution" (`:112`).
#[test]
fn every_field_is_prepared_and_every_commit_runs_once() {
    let registry = DeepSeekLlmApiExtensions::default();
    let accepts: Arc<Mutex<Vec<String>>> = Arc::default();
    registry
        .register(
            "first",
            fixed("first", Ok(Some(json!({ "a": 1 }))), &accepts, None),
        )
        .unwrap();
    registry
        .register("absent", fixed("absent", Ok(None), &accepts, None))
        .unwrap();
    registry
        .register(
            "second",
            fixed("second", Ok(Some(json!([2]))), &accepts, None),
        )
        .unwrap();
    let body = json!({ "model": "m" });
    let prepared = registry.prepare(&request(&body));
    assert_eq!(
        prepared.fields,
        [
            ("first".into(), json!({ "a": 1 })),
            ("second".into(), json!([2]))
        ]
    );
    assert!(accepts.lock().unwrap().is_empty());
    assert_eq!(prepared.accept(), Ok(()));
    assert_eq!(*accepts.lock().unwrap(), ["first", "second"]);
}

/// dsh: "settles every acceptance callback before reporting one or several
/// failures" (`:90`).
#[test]
fn every_commit_runs_before_failures_are_reported() {
    let registry = DeepSeekLlmApiExtensions::default();
    let accepts: Arc<Mutex<Vec<String>>> = Arc::default();
    registry
        .register(
            "a",
            fixed("a", Ok(Some(json!(1))), &accepts, Some("a failed")),
        )
        .unwrap();
    registry
        .register("b", fixed("b", Ok(Some(json!(2))), &accepts, None))
        .unwrap();
    registry
        .register(
            "c",
            fixed("c", Ok(Some(json!(3))), &accepts, Some("c failed")),
        )
        .unwrap();
    let body = json!({});
    assert_eq!(
        registry.prepare(&request(&body)).accept(),
        Err(vec!["a failed".into(), "c failed".into()])
    );
    assert_eq!(*accepts.lock().unwrap(), ["a", "b", "c"]);
}

/// dsh: "rejects duplicate fields" (`:72`) and "rejects invalid field
/// names and omits a failing field, warning once" (`:124`).
#[test]
fn names_are_checked_and_a_failing_field_is_left_out_with_one_warning() {
    let warnings: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&warnings);
    let registry = DeepSeekLlmApiExtensions::new(Arc::new(move |line: &str| {
        heard.lock().unwrap().push(line.into());
    }));
    let accepts: Arc<Mutex<Vec<String>>> = Arc::default();
    for name in ["", " padded", "padded "] {
        assert_eq!(
            registry
                .register(name, fixed("x", Ok(None), &accepts, None))
                .unwrap_err(),
            "deepseek-llm-api-extensions: field must be a non-blank trimmed string"
        );
    }
    registry
        .register("ok", fixed("ok", Ok(Some(json!(true))), &accepts, None))
        .unwrap();
    assert_eq!(
        registry
            .register("ok", fixed("ok", Ok(None), &accepts, None))
            .unwrap_err(),
        "deepseek-llm-api-extensions: field \"ok\" is already registered"
    );
    registry
        .register(
            "broken",
            fixed("broken", Err("no state".into()), &accepts, None),
        )
        .unwrap();
    let body = json!({});
    for _ in 0..2 {
        let prepared = registry.prepare(&request(&body));
        assert_eq!(prepared.fields, [("ok".into(), json!(true))]);
    }
    assert_eq!(
        *warnings.lock().unwrap(),
        [
            "deepseek-llm-api-extensions: omitting field \"broken\" from this request because its preparation failed: no state"
        ]
    );
}

/// The fields go after the base body's, the base bytes unchanged, and a
/// field the base already has is refused in dsh's words
/// (`llm-deepseek/src/request-extensions.ts:35-40`).
#[test]
fn fields_merge_after_the_base_and_a_collision_is_refused() {
    let base = br#"{"model":"m","stream":true}"#;
    assert_eq!(merge(base, &[]).unwrap(), base);
    assert_eq!(
        String::from_utf8(
            merge(
                base,
                &[
                    ("dsh_session_log".into(), json!({ "version": 1 })),
                    ("x".into(), json!(2))
                ]
            )
            .unwrap()
        )
        .unwrap(),
        r#"{"model":"m","stream":true,"dsh_session_log":{"version":1},"x":2}"#
    );
    assert_eq!(
        String::from_utf8(merge(b"{}", &[("x".into(), json!(2))]).unwrap()).unwrap(),
        r#"{"x":2}"#
    );
    assert_eq!(
        merge(base, &[("model".into(), json!("other"))]).unwrap_err(),
        "DeepSeek request extension field \"model\" collides with the base request"
    );
}
