//! The approvals and questions of chats a `/chat` request opened, held for
//! the browser: each is announced on the chat's open streams, which pause
//! on it, and waits until an `answer` settles it or its request is
//! cancelled. Other chats' pass on, so the eval runner still answers
//! through the runtime's own channel. (Play This Life:
//! `ChatStreams.pause`, `pending`, and the prepended `approval/request`
//! and `user-questions/request` listeners.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use karaka_fs::AbortSignal;
use karaka_identity::{ApplicationOwner, same_owner};
use karaka_session::{SessionId, random_uuid};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::failure::Failure;

/// An approval's event name. (`APPROVAL`.)
pub const APPROVAL: &str = "approval/request";
/// A question's event name. (`QUESTION`.)
pub const QUESTION: &str = "user-questions/request";

/// One waiting interaction.
struct Pending {
    event_id: String,
    chat_id: SessionId,
    owner: ApplicationOwner,
    event: &'static str,
    request: Value,
    resolve: Option<oneshot::Sender<Value>>,
}

impl Pending {
    /// Its stream frame. (`pause`'s `interaction`.)
    fn frame(&self) -> Value {
        json!({
            "type": "interaction",
            "eventId": self.event_id,
            "event": self.event,
            "request": self.request,
        })
    }
}

/// One open stream's pause channel, by its id.
type PauseSender = (u64, mpsc::UnboundedSender<Value>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The interaction ended without an answer: its request was cancelled.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Interaction cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// The waiting interactions, and each chat's open streams' pause channels.
#[derive(Default)]
pub struct Interactions {
    pending: Mutex<Vec<Pending>>,
    streams: Mutex<HashMap<SessionId, Vec<PauseSender>>>,
    next: AtomicU64,
}

/// A stream's pause channel, removed when dropped.
pub struct Pauses {
    interactions: Arc<Interactions>,
    chat_id: SessionId,
    id: u64,
    pub(crate) receiver: mpsc::UnboundedReceiver<Value>,
}

impl Drop for Pauses {
    fn drop(&mut self) {
        let mut streams = lock(&self.interactions.streams);
        if let Some(list) = streams.get_mut(&self.chat_id) {
            list.retain(|(id, _)| *id != self.id);
            if list.is_empty() {
                streams.remove(&self.chat_id);
            }
        }
    }
}

impl Interactions {
    /// Hears the interactions of `chat` raised from now on.
    pub fn listen(self: &Arc<Self>, chat: &SessionId) -> Pauses {
        let (sender, receiver) = mpsc::unbounded_channel();
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        lock(&self.streams)
            .entry(chat.clone())
            .or_default()
            .push((id, sender));
        Pauses {
            interactions: Arc::clone(self),
            chat_id: chat.clone(),
            id,
            receiver,
        }
    }

    /// The frame of an interaction `chat` waits on, if any. (`attach`'s
    /// `waiting`.)
    pub fn waiting(&self, chat: &SessionId) -> Option<Value> {
        lock(&self.pending)
            .iter()
            .find(|item| item.chat_id == *chat)
            .map(Pending::frame)
    }

    /// Holds `request` for the browser until it is answered: announced on
    /// `chat`'s open streams, settled by [`answer`](Self::answer), or
    /// ended by `signal`. (`ChatStreams.pause`.)
    ///
    /// # Errors
    ///
    /// The request was cancelled.
    pub async fn pause(
        &self,
        event: &'static str,
        chat: &SessionId,
        owner: &ApplicationOwner,
        request: Value,
        signal: Option<AbortSignal>,
    ) -> Result<Value, Cancelled> {
        let (resolve, settled) = oneshot::channel();
        let item = Pending {
            event_id: random_uuid(),
            chat_id: chat.clone(),
            owner: owner.clone(),
            event,
            request,
            resolve: Some(resolve),
        };
        let frame = item.frame();
        let event_id = item.event_id.clone();
        lock(&self.pending).push(item);
        // However the wait ends, the item goes.
        let _withdraw = Withdraw {
            interactions: self,
            event_id,
        };
        if signal.as_ref().is_some_and(AbortSignal::is_aborted) {
            return Err(Cancelled);
        }
        if let Some(streams) = lock(&self.streams).get(chat) {
            for (_, stream) in streams {
                let _ = stream.send(frame.clone());
            }
        }
        tokio::select! {
            outcome = settled => outcome.map_err(|_| Cancelled),
            () = async {
                match &signal {
                    Some(signal) => signal.wait().await,
                    None => std::future::pending().await,
                }
            } => Err(Cancelled),
        }
    }

    /// Settles the interaction `event_id` of `chat` for `owner` with
    /// `outcome`, checked against its kind.
    ///
    /// # Errors
    ///
    /// `This request is no longer waiting for an answer.` (409) for one
    /// not waiting, another chat's or another owner's; `Invalid answer.`
    /// (400) for an outcome its kind doesn't take.
    pub fn answer(
        &self,
        event_id: &str,
        chat: &SessionId,
        owner: &ApplicationOwner,
        outcome: &Value,
    ) -> Result<(), Failure> {
        let mut pending = lock(&self.pending);
        let item = Self::find(&mut pending, event_id, chat, owner, outcome)?;
        if let Some(resolve) = item.resolve.take() {
            let _ = resolve.send(outcome.clone());
        }
        Ok(())
    }

    /// Whether [`answer`](Self::answer) would take `outcome`, settling
    /// nothing.
    ///
    /// # Errors
    ///
    /// As `answer`.
    pub fn check(
        &self,
        event_id: &str,
        chat: &SessionId,
        owner: &ApplicationOwner,
        outcome: &Value,
    ) -> Result<(), Failure> {
        Self::find(&mut lock(&self.pending), event_id, chat, owner, outcome).map(drop)
    }

    fn find<'a>(
        pending: &'a mut [Pending],
        event_id: &str,
        chat: &SessionId,
        owner: &ApplicationOwner,
        outcome: &Value,
    ) -> Result<&'a mut Pending, Failure> {
        let Some(item) = pending.iter_mut().find(|item| {
            item.event_id == event_id
                && item.chat_id == *chat
                && same_owner(&item.owner, owner)
                && item.resolve.is_some()
        }) else {
            return Err(Failure::new(
                "This request is no longer waiting for an answer.",
                409,
            ));
        };
        let valid = match item.event {
            APPROVAL => matches!(outcome.as_str(), Some("allowed-once" | "rejected")),
            _ => valid_answers(outcome),
        };
        if !valid {
            return Err(Failure::new("Invalid answer.", 400));
        }
        Ok(item)
    }
}

/// Play This Life's question outcome: exactly `{ answers }`, each exactly
/// `{ id, selected, custom? }`, `selected` a list of strings.
fn valid_answers(outcome: &Value) -> bool {
    let strict = |map: &Map<String, Value>, keys: &[&str]| {
        map.keys().all(|key| keys.contains(&key.as_str()))
    };
    let Some(map) = outcome.as_object() else {
        return false;
    };
    let Some(Value::Array(answers)) = map.get("answers") else {
        return false;
    };
    strict(map, &["answers"])
        && answers.iter().all(|answer| {
            answer.as_object().is_some_and(|answer| {
                strict(answer, &["id", "selected", "custom"])
                    && answer.get("id").is_some_and(Value::is_string)
                    && answer
                        .get("selected")
                        .and_then(Value::as_array)
                        .is_some_and(|selected| selected.iter().all(Value::is_string))
                    && answer.get("custom").is_none_or(Value::is_string)
            })
        })
}

struct Withdraw<'a> {
    interactions: &'a Interactions,
    event_id: String,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        lock(&self.interactions.pending).retain(|item| item.event_id != self.event_id);
    }
}

#[cfg(test)]
mod tests {
    use karaka_identity::{ApplicationId, TenantId, UserId};

    use super::*;

    fn owner(user: &str) -> ApplicationOwner {
        ApplicationOwner {
            application_id: ApplicationId::new("app"),
            tenant_id: TenantId::new("tenant"),
            user_id: UserId::new(user),
        }
    }

    #[test]
    fn a_question_answer_is_checked_as_play_this_life_checks_it() {
        assert!(valid_answers(&json!({ "answers": [] })));
        assert!(valid_answers(
            &json!({ "answers": [{ "id": "q", "selected": ["Yes"], "custom": "and more" }] })
        ));
        for bad in [
            json!({}),
            json!({ "answers": [], "extra": 1 }),
            json!({ "answers": [{ "id": "q" }] }),
            json!({ "answers": [{ "id": "q", "selected": [1] }] }),
            json!({ "answers": [{ "id": "q", "selected": [], "other": 1 }] }),
            json!({ "answers": [{ "id": "q", "selected": [], "custom": 2 }] }),
            json!("allowed-once"),
        ] {
            assert!(!valid_answers(&bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn an_interaction_pauses_its_chats_streams_until_answered() {
        let interactions = Arc::new(Interactions::default());
        let chat = SessionId::new("chat");
        let mut pauses = interactions.listen(&chat);
        let user = owner("user");
        let waiting = interactions.pause(
            APPROVAL,
            &chat,
            &user,
            json!({ "agent": { "id": "chat" }, "toolName": "write" }),
            None,
        );
        let answering = async {
            let frame = pauses.receiver.recv().await.unwrap();
            assert_eq!(frame["type"], "interaction");
            assert_eq!(frame["event"], APPROVAL);
            assert_eq!(interactions.waiting(&chat), Some(frame.clone()));
            let id = frame["eventId"].as_str().unwrap();
            assert_eq!(
                interactions.answer(id, &chat, &owner("other"), &json!("rejected")),
                Err(Failure::new(
                    "This request is no longer waiting for an answer.",
                    409
                ))
            );
            assert_eq!(
                interactions.answer(id, &chat, &owner("user"), &json!("allowed-always")),
                Err(Failure::new("Invalid answer.", 400))
            );
            interactions
                .answer(id, &chat, &owner("user"), &json!("allowed-once"))
                .unwrap();
        };
        let (outcome, ()) = tokio::join!(waiting, answering);
        assert_eq!(outcome.unwrap(), json!("allowed-once"));
        assert_eq!(interactions.waiting(&chat), None);
    }
}
