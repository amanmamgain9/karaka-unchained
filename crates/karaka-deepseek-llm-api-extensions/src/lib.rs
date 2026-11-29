//! dsh's DeepSeek request-extension registry
//! (`@deepseek-ai/dsh-deepseek-llm-api-extensions`,
//! `packages/llm/deepseek-llm-api-extensions`): plugins own top-level
//! fields of the official DeepSeek request, and the DeepSeek profile
//! prepares them all for each request and accepts them together once the
//! provider answers 2xx (`llm-deepseek/src/request-extensions.ts`,
//! `adapter.ts:122-163`).
//!
//! A field's provider sees the serialized base request, the session it is
//! for and its purpose, and gives a value, or none for this request, and
//! optionally what to commit once the request is accepted, such as
//! `session-log-deepseek`'s watermark.
//!
//! dsh's preparation is async and cancellable; here it is synchronous, as
//! Karaka's DeepSeek profile writes its body before the stream starts, and
//! every provider so far answers from what it already holds.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use karaka_model::RequestPurpose;
use serde_json::Value;

/// Where the registry's warnings go: dsh's `ctx.logger.warn`.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The request a field is prepared for. (`DeepSeekLlmApiExtensionRequest`.)
#[derive(Clone, Copy, Debug)]
pub struct ExtensionRequest<'a> {
    /// The base request body, before any field is merged.
    pub body: &'a Value,
    /// The session the request is for, when there is one.
    pub session_id: Option<&'a str>,
    pub purpose: Option<RequestPurpose>,
}

/// What a commit after the provider's 2xx does; an error is warned about,
/// and the request still stands.
pub type Accept = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// One field's value for one request, and what to commit once the request
/// is accepted. (`PreparedDeepSeekLlmApiExtension`.)
pub struct PreparedExtension {
    pub value: Value,
    pub accept: Option<Accept>,
}

impl fmt::Debug for PreparedExtension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedExtension")
            .field("value", &self.value)
            .field("accept", &self.accept.is_some())
            .finish()
    }
}

/// The owner of one field. (`DeepSeekLlmApiExtensionProvider`.)
pub trait ExtensionProvider: Send + Sync {
    /// The field for `request`, or `None` when it has no value this time.
    ///
    /// # Errors
    ///
    /// The field can't be prepared; it is left out of this request, and the
    /// first failure for a field is warned about.
    fn prepare(&self, request: &ExtensionRequest<'_>) -> Result<Option<PreparedExtension>, String>;
}

/// Every field prepared for one request, and their joint commit.
/// (`PreparedDeepSeekLlmApiExtensions`.)
#[derive(Default)]
pub struct PreparedExtensions {
    /// The fields to merge, in the order their providers registered.
    pub fields: Vec<(String, Value)>,
    accepts: Vec<Accept>,
}

impl PreparedExtensions {
    /// Commits every provider's state, after the provider's 2xx. Every
    /// commit runs, whatever the others do. (`acceptAll`.)
    ///
    /// # Errors
    ///
    /// The commits that failed, each in its own words.
    pub fn accept(self) -> Result<(), Vec<String>> {
        let failures: Vec<String> = self
            .accepts
            .into_iter()
            .filter_map(|accept| accept().err())
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures)
        }
    }
}

impl fmt::Debug for PreparedExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedExtensions")
            .field("fields", &self.fields)
            .field("accepts", &self.accepts.len())
            .finish()
    }
}

/// The registry. (`DeepSeekLlmApiExtensionRegistry`.)
pub struct DeepSeekLlmApiExtensions {
    providers: RwLock<Vec<(String, Arc<dyn ExtensionProvider>)>>,
    /// Fields whose preparation failure was already warned about.
    warned: Mutex<HashSet<String>>,
    log: Log,
}

impl Default for DeepSeekLlmApiExtensions {
    fn default() -> Self {
        Self::new(Arc::new(|_| {}))
    }
}

impl DeepSeekLlmApiExtensions {
    pub fn new(log: Log) -> Self {
        Self {
            providers: RwLock::new(Vec::new()),
            warned: Mutex::new(HashSet::new()),
            log,
        }
    }

    /// Makes `provider` the sole owner of `field`. (`register`,
    /// `index.ts:75-99`.) Plugins never unload, so nothing releases it.
    ///
    /// # Errors
    ///
    /// A blank or untrimmed name, or one already registered, in dsh's
    /// words.
    pub fn register(
        &self,
        field: &str,
        provider: Arc<dyn ExtensionProvider>,
    ) -> Result<(), String> {
        if field.is_empty() || field.trim() != field {
            return Err(
                "deepseek-llm-api-extensions: field must be a non-blank trimmed string".into(),
            );
        }
        let mut providers = self
            .providers
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if providers.iter().any(|(name, _)| name == field) {
            return Err(format!(
                "deepseek-llm-api-extensions: field {} is already registered",
                Value::String(field.into())
            ));
        }
        providers.push((field.to_owned(), provider));
        Ok(())
    }

    /// Every registered field for `request`. A provider that fails is left
    /// out of this request, and its first failure warned about.
    /// (`prepare`, `index.ts:101-141`.)
    pub fn prepare(&self, request: &ExtensionRequest<'_>) -> PreparedExtensions {
        let providers = self
            .providers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut prepared = PreparedExtensions::default();
        for (field, provider) in providers {
            match provider.prepare(request) {
                Ok(Some(extension)) => {
                    prepared.fields.push((field, extension.value));
                    if let Some(accept) = extension.accept {
                        prepared.accepts.push(accept);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let first = self
                        .warned
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(field.clone());
                    if first {
                        (self.log)(&format!(
                            "deepseek-llm-api-extensions: omitting field {} from this request because its preparation failed: {error}",
                            Value::String(field.clone())
                        ));
                    }
                }
            }
        }
        prepared
    }

    /// Warns about failed commits, as dsh's DeepSeek adapter does once per
    /// route (`llm-deepseek/src/host.ts:42-47`).
    pub fn warn(&self, line: &str) {
        (self.log)(line);
    }
}

impl fmt::Debug for DeepSeekLlmApiExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fields: Vec<String> = self
            .providers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(field, _)| field.clone())
            .collect();
        f.debug_struct("DeepSeekLlmApiExtensions")
            .field("fields", &fields)
            .finish_non_exhaustive()
    }
}

/// Provides the registry, empty. (dsh: the `deepseek-llm-api-extensions`
/// row.)
#[derive(Default)]
pub struct DeepSeekLlmApiExtensionsPlugin {
    log: Option<Log>,
}

impl DeepSeekLlmApiExtensionsPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends the registry's warnings to `log`; without it they go nowhere.
    pub fn on_log(mut self, log: Log) -> Self {
        self.log = Some(log);
        self
    }
}

impl fmt::Debug for DeepSeekLlmApiExtensionsPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekLlmApiExtensionsPlugin")
            .field("log", &self.log.is_some())
            .finish()
    }
}

impl Plugin for DeepSeekLlmApiExtensionsPlugin {
    fn name(&self) -> &str {
        "deepseek-llm-api-extensions"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<DeepSeekLlmApiExtensions>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let log = self.log.clone().unwrap_or_else(|| Arc::new(|_| {}));
        ctx.provide(Arc::new(DeepSeekLlmApiExtensions::new(log)));
        Ok(())
    }
}

/// `body`, the serialized base request, with `fields` merged at its top
/// level, after the base fields, as dsh's `{ ...body, ...fields }`.
/// (`prepareRequestExtensions`, `llm-deepseek/src/request-extensions.ts:20-62`.)
///
/// # Errors
///
/// `DeepSeek request extension field "x" collides with the base request`,
/// in dsh's words, or a body that isn't a JSON object.
pub fn merge(body: &[u8], fields: &[(String, Value)]) -> Result<Vec<u8>, String> {
    if fields.is_empty() {
        return Ok(body.to_vec());
    }
    let base: serde_json::Map<String, Value> = serde_json::from_slice(body)
        .map_err(|error| format!("the DeepSeek request body isn't a JSON object: {error}"))?;
    for (field, _) in fields {
        if base.contains_key(field) {
            return Err(format!(
                "DeepSeek request extension field {} collides with the base request",
                Value::String(field.clone())
            ));
        }
    }
    // The base bytes as they were, then each field, before the closing brace.
    let end = body
        .iter()
        .rposition(|byte| *byte == b'}')
        .ok_or("the DeepSeek request body isn't a JSON object")?;
    let mut merged = body[..end].to_vec();
    let mut first = base.is_empty();
    for (field, value) in fields {
        if !first {
            merged.push(b',');
        }
        first = false;
        merged.extend(serde_json::to_vec(&Value::String(field.clone())).expect("a string is JSON"));
        merged.push(b':');
        merged.extend(serde_json::to_vec(value).expect("a value is JSON"));
    }
    merged.push(b'}');
    Ok(merged)
}
