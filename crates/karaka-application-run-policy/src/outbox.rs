//! The usage outbox: records waiting to be posted, kept in memory until
//! the endpoint takes them. (Play This Life:
//! `karaka/plugins/application-run-policy/usage-outbox.mjs`.)
//!
//! A record is keyed by its chat and event sequence, so one enqueued again
//! replaces itself, in its place, rather than going twice. A flush posts
//! them in order, one request each, and stops at the first failure, which
//! keeps that record and the rest for the next flush. Payloads carry
//! accounting and identity, never conversation content.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use karaka_server_auth::ServiceCredentials;
use karaka_server_auth::token::Purpose;
use serde_json::{Map, Value};

/// How long one delivery may take. (`AbortSignal.timeout(10_000)`.)
const TIMEOUT: Duration = Duration::from_secs(10);

/// The purpose each request's token is signed for, to the application.
/// (`signServiceCredential("karaka", "usage")`; `docs/service-tokens.md`.)
const PURPOSE: Purpose = Purpose::Usage;

pub(crate) struct Outbox {
    url: String,
    /// The application the tokens are signed to.
    application: String,
    client: reqwest::Client,
    credentials: Arc<dyn ServiceCredentials>,
    /// In the order the keys were first enqueued, as a JavaScript `Map`.
    pending: Mutex<Vec<(String, Map<String, Value>)>>,
    /// One flush at a time.
    delivery: tokio::sync::Mutex<()>,
}

impl Outbox {
    pub fn new(
        url: String,
        application: String,
        credentials: Arc<dyn ServiceCredentials>,
    ) -> Result<Self, String> {
        // No redirect is followed: `redirect: "error"` fails one, and a
        // redirect's status isn't 2xx, so it fails here too.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| format!("couldn't build the usage client: {error}"))?;
        Ok(Self {
            url,
            application,
            client,
            credentials,
            pending: Mutex::new(Vec::new()),
            delivery: tokio::sync::Mutex::new(()),
        })
    }

    fn pending(&self) -> MutexGuard<'_, Vec<(String, Map<String, Value>)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps `record` until it is delivered. (The outbox: `enqueue`.)
    pub fn enqueue(&self, record: Map<String, Value>) {
        let key = format!(
            "{}:{}",
            text(record.get("chatId")),
            text(record.get("eventSequence"))
        );
        let mut pending = self.pending();
        match pending.iter_mut().find(|(known, _)| *known == key) {
            Some(entry) => entry.1 = record,
            None => pending.push((key, record)),
        }
    }

    /// How many records wait.
    pub fn len(&self) -> usize {
        self.pending().len()
    }

    /// Posts every waiting record, the oldest first, including any that
    /// arrive meanwhile, and stops at the first failure. (The outbox:
    /// `flush`.)
    ///
    /// # Errors
    ///
    /// `Usage delivery failed.` for a status that isn't 2xx; otherwise the
    /// signer's or the request's failure.
    pub async fn flush(&self) -> Result<(), String> {
        let _one_at_a_time = self.delivery.lock().await;
        loop {
            let Some((key, record)) = self.pending().first().cloned() else {
                return Ok(());
            };
            // A fresh token for every attempt, a retry too: the
            // application's replay cache refuses one sent twice.
            let token = self.credentials.sign(&self.application, PURPOSE, None)?;
            let body = Value::Object(record).to_string();
            let response = self
                .client
                .post(&self.url)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(body)
                .timeout(TIMEOUT)
                .send()
                .await
                .map_err(|error| format!("Usage delivery failed: {error}"))?;
            if !response.status().is_success() {
                return Err("Usage delivery failed.".into());
            }
            self.pending().retain(|(known, _)| *known != key);
        }
    }
}

/// A key part as JavaScript's template string shows it.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => "undefined".into(),
    }
}
