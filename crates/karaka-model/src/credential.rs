//! A route whose credential isn't configured: registered, known to the
//! registry and the catalog, and refused on each call. (dsh: an adapter
//! that resolves its `apiKeyEnv` per request and throws
//! `MISSING_CREDENTIAL` when nothing supplies it, such as
//! `llm-deepseek-api-key/src/index.ts:19-34`.)

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;

use crate::{
    ErrorKind, Event, EventStream, Model, ModelError, ModelInfo, ModelInfoError, Request,
    RetryPolicy,
};

/// `inner`, refusing every call with `message` before anything is sent.
/// The rest, what it knows of its models and its retry policy, is
/// `inner`'s.
pub struct MissingCredential {
    inner: Arc<dyn Model>,
    message: String,
}

impl MissingCredential {
    pub fn new(inner: Arc<dyn Model>, message: impl Into<String>) -> Self {
        Self {
            inner,
            message: message.into(),
        }
    }
}

impl Model for MissingCredential {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn stream(&self, _: Request) -> EventStream {
        Box::pin(Refusal(Some(ModelError::new(
            ErrorKind::Auth,
            self.message.clone(),
        ))))
    }

    fn retry_policy(&self) -> RetryPolicy {
        self.inner.retry_policy()
    }

    fn model_info(&self, model: &str) -> Result<ModelInfo, ModelInfoError> {
        self.inner.model_info(model)
    }
}

/// One error, then the end.
struct Refusal(Option<ModelError>);

impl Stream for Refusal {
    type Item = Result<Event, ModelError>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.take().map(Err))
    }
}
