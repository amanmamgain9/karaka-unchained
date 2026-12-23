//! The browser chat: `POST /karaka/browser/chat`, one operation per
//! request, whose response streams the chat's events as NDJSON until the
//! turn ends or pauses for the user. Every operation names `after`, the
//! last event the browser has, so a retry or a reattach delivers each
//! event once. (Play This Life: `handleChat`, `ChatStreams`, `steer`,
//! `endsAtReply`, `liveLog` and `openTurn`.)
//!
//! The frames, one JSON object a line:
//!
//! - `{"type":"ack","duplicate":…}`, once the operation ran;
//! - `{"type":"event","event":…}`, each session event after `after`;
//! - `{"type":"text-delta","cursor":…,"text":…}`, assistant text as it
//!   streams, once caught up;
//! - `{"type":"end","reason":"turn"|"idle"|"pause"}`;
//! - `{"type":"error","error":{code,message,details}}`;
//!
//! and a bare newline every 15 s, to keep the connection open.

use std::sync::Arc;
use std::time::Duration;

use crate::interactions::{APPROVAL, Pauses, QUESTION};
use http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue};
use karaka_browser_auth::BrowserCaller;
use karaka_identity::ApplicationOwner;
use karaka_session::{
    CancelCause, Entry, SessionId, UserMessage, UserRole, UserSource, random_uuid,
};
use karaka_transport_http::{Address, Content, Live, Prompt, Subscription, application_state};
use karaka_user_approval::{ApprovalAnswerer, ApprovalFuture, ApprovalNext, ApprovalRequest};
use karaka_user_questions::{
    AnswerFuture, AnswerNext, QuestionAnswerer, QuestionError, QuestionRequest,
};
use karaka_webserver::{BodySender, Response, body};
use serde_json::{Map, Value, json};

use crate::failure::Failure;
use crate::routes::Routes;

/// The chat route's path.
pub const CHAT_PATH: &str = "/karaka/browser/chat";
/// How often an open stream writes a newline. (`KEEPALIVE_MS`.)
pub const KEEPALIVE: Duration = Duration::from_secs(15);
/// The preset a browser chat runs under, unless the row says otherwise.
/// (`CHAT_AGENT`.)
pub const DEFAULT_CHAT_AGENT: &str = "main-agent";

/// One chat operation. (Play This Life: `chatRequest`.)
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    Prompt { request_id: String, content: Value },
    Answer { event_id: String, outcome: Value },
    Attach,
    Cancel,
}

/// A chat request: the operation, its chat, and the last event the
/// browser has.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub operation: Operation,
    pub chat_id: String,
    pub after: i64,
}

/// A string of 1 to `max` characters.
fn bounded(map: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    let text = map.get(key)?.as_str()?;
    let length = text.encode_utf16().count();
    (1..=max).contains(&length).then(|| text.to_owned())
}

/// Reads a chat request as Play This Life's schema does: a strict object
/// per `op`, `chatId` 1 to 128 characters, `after` an integer of at least
/// -1, a prompt's `requestId` 1 to 128 characters and its `content` a
/// list, an answer's `eventId` non-empty. `None` for anything else.
pub fn parse_chat_request(value: &Value) -> Option<ChatRequest> {
    let map = value.as_object()?;
    let op = map.get("op")?.as_str()?;
    let keys: &[&str] = match op {
        "prompt" => &["op", "chatId", "after", "requestId", "content"],
        "answer" => &["op", "chatId", "after", "eventId", "outcome"],
        "attach" | "cancel" => &["op", "chatId", "after"],
        _ => return None,
    };
    if map.keys().any(|key| !keys.contains(&key.as_str())) {
        return None;
    }
    let chat_id = bounded(map, "chatId", 128)?;
    let after = map.get("after")?.as_f64()?;
    if after.fract() != 0.0 || after < -1.0 || after > 9_007_199_254_740_991.0 {
        return None;
    }
    let operation = match op {
        "prompt" => Operation::Prompt {
            request_id: bounded(map, "requestId", 128)?,
            content: match map.get("content")? {
                Value::Array(_) => map["content"].clone(),
                _ => return None,
            },
        },
        "answer" => Operation::Answer {
            event_id: map
                .get("eventId")?
                .as_str()
                .filter(|id| !id.is_empty())?
                .to_owned(),
            outcome: map.get("outcome").cloned().unwrap_or(Value::Null),
        },
        "attach" => Operation::Attach,
        _ => Operation::Cancel,
    };
    Some(ChatRequest {
        operation,
        chat_id,
        after: after as i64,
    })
}

/// Whether the log's last turn boundary is a start. (`openTurn`.)
pub fn open_turn(log: &[Entry]) -> bool {
    log.iter()
        .rev()
        .find(|entry| matches!(entry.event.event_type(), "turn/start" | "turn/end"))
        .is_some_and(|entry| entry.event.event_type() == "turn/start")
}

/// When a stream ends by itself.
enum Ends {
    /// At the next `turn/end`.
    Turn,
    /// At the `turn/end` after the prompt's own echo, not an earlier turn
    /// the browser missed. (`endsAtReply`.)
    Reply { request_id: String, echoed: bool },
}

impl Ends {
    fn at(&mut self, entry: &Entry, json: &Value) -> bool {
        let turn_end = entry.event.event_type() == "turn/end";
        match self {
            Self::Turn => turn_end,
            Self::Reply { request_id, echoed } => {
                if entry.event.event_type() == "user/message"
                    && json["data"]["source"]["rpcId"].as_str() == Some(request_id.as_str())
                {
                    *echoed = true;
                }
                *echoed && turn_end
            }
        }
    }
}

/// One open stream. (Play This Life: `ChatStreams.open`'s `stream`.)
pub(crate) struct Stream {
    sender: BodySender,
    cursor: i64,
    ends: Ends,
    live: Subscription<Live>,
    /// The chat's interactions raised while this stream is open.
    pauses: Pauses,
    done: bool,
}

impl Stream {
    async fn write(&mut self, frame: &Value) {
        if self.done {
            return;
        }
        if self.sender.send(format!("{frame}\n")).await.is_err() {
            self.done = true;
        }
    }

    async fn deliver(&mut self, entry: &Entry) {
        let seq = entry.seq.0 as i64;
        if self.done || seq <= self.cursor {
            return;
        }
        self.cursor = seq;
        let event = serde_json::to_value(entry).unwrap_or(Value::Null);
        self.write(&json!({ "type": "event", "event": event }))
            .await;
        if self.ends.at(entry, &event) {
            self.end("turn").await;
        }
    }

    /// Announces an interaction the turn waits on, and ends: the browser
    /// answers it with a request of its own. (`pause`.)
    async fn pause(&mut self, frame: &Value) {
        self.write(frame).await;
        self.end("pause").await;
    }

    pub(crate) async fn end(&mut self, reason: &str) {
        self.write(&json!({ "type": "end", "reason": reason }))
            .await;
        self.done = true;
    }

    async fn fail(&mut self, failure: &Failure, routes: &Routes) {
        let (_, code, message) = failure.exposed("chat", &routes.log);
        self.write(&json!({
            "type": "error",
            "error": { "code": code, "message": message, "details": {} },
        }))
        .await;
        self.done = true;
    }

    /// Delivers `log`, then what arrived meanwhile; text streamed before
    /// it caught up is dropped, as the browser reads it from the events.
    /// (`catchUp`.)
    async fn catch_up(&mut self, log: &[Entry]) {
        for entry in log {
            self.deliver(entry).await;
        }
        while let Some(item) = self.live.try_recv() {
            if let Live::Event(entry) = item {
                self.deliver(&entry).await;
            }
        }
    }

    /// Live, until it ends, the browser goes, or the session's fan-out
    /// does; a newline every [`KEEPALIVE`].
    async fn follow(&mut self) {
        let mut keepalive =
            tokio::time::interval_at(tokio::time::Instant::now() + KEEPALIVE, KEEPALIVE);
        while !self.done {
            tokio::select! {
                item = self.live.recv() => match item {
                    Some(Live::Event(entry)) => self.deliver(&entry).await,
                    Some(Live::TextDelta { cursor, text }) => {
                        if cursor >= self.cursor {
                            self.write(&json!({ "type": "text-delta", "cursor": cursor, "text": text })).await;
                        }
                    }
                    None => self.done = true,
                },
                Some(frame) = self.pauses.receiver.recv() => self.pause(&frame).await,
                _ = keepalive.tick() => {
                    if self.sender.send("\n").await.is_err() {
                        self.done = true;
                    }
                }
                () = self.sender.closed() => self.done = true,
            }
        }
    }
}

impl Routes {
    /// Opens a stream for `chat`, before the operation runs, so the events
    /// it appends are heard. (`ChatStreams.open`.)
    fn open(
        &self,
        chat: &SessionId,
        after: i64,
        ends: Ends,
        mut headers: HeaderMap,
    ) -> (Stream, Response) {
        let (sender, stream_body) = body::channel(64);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-ndjson"),
        );
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let mut response = Response::new(stream_body);
        *response.headers_mut() = headers;
        let stream = Stream {
            sender,
            cursor: after,
            ends,
            live: self.hub.follow(chat),
            pauses: self.interactions.listen(chat),
            done: false,
        };
        (stream, response)
    }

    /// `POST /karaka/browser/chat`. (Play This Life: `handleChat`.)
    pub async fn chat<B>(self: &Arc<Self>, request: http::Request<B>) -> Response
    where
        B: http_body::Body<Data = bytes::Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let mut headers = HeaderMap::new();
        match self.start_chat(request, &mut headers).await {
            Ok(Some(response)) => response,
            Ok(None) => {
                let mut response = Response::new(body::empty());
                *response.status_mut() = http::StatusCode::NO_CONTENT;
                *response.headers_mut() = headers;
                response
            }
            Err(failure) => failure.respond("chat", &self.log, headers),
        }
    }

    async fn start_chat<B>(
        self: &Arc<Self>,
        request: http::Request<B>,
        headers: &mut HeaderMap,
    ) -> Result<Option<Response>, Failure>
    where
        B: http_body::Body<Data = bytes::Bytes> + Unpin,
        B::Error: std::fmt::Display,
    {
        let Some(browser) = self.read_browser_request(request, headers).await? else {
            return Ok(None);
        };
        let Some(chat) = parse_chat_request(&browser.body) else {
            return Err(Failure::new("Invalid chat request.", 400));
        };
        if chat.chat_id != browser.caller.chat_id.as_str() {
            return Err(Failure::new("Chat access is forbidden.", 403));
        }
        let chat_id = SessionId::new(&chat.chat_id);
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(chat_id.clone());
        let owner = browser.caller.owner.clone();
        let (stream, response, run) = match chat.operation {
            Operation::Prompt {
                request_id,
                content,
            } => {
                let prompt = Prompt::parse(&json!({
                    "tenantId": "-", "userId": "-", "requestId": request_id, "content": content.clone(),
                }))
                .map_err(|_| Failure::new("Invalid chat request.", 400))?;
                let admitted = self
                    .admission
                    .admit(
                        &browser.token,
                        &browser.caller,
                        "applicationPrompt",
                        &json!({ "chatId": chat.chat_id, "requestId": request_id, "content": content }),
                    )
                    .await?;
                self.grants.save(
                    &owner,
                    &chat.chat_id,
                    &request_id,
                    &admitted,
                    crate::admission::now_ms(),
                )?;
                let ends = Ends::Reply {
                    request_id: request_id.clone(),
                    echoed: false,
                };
                let (stream, response) = self.open(&chat_id, chat.after, ends, headers.clone());
                (
                    stream,
                    response,
                    Run::Prompt {
                        request_id,
                        content: prompt.content,
                    },
                )
            }
            Operation::Attach => {
                if let Some(session) = self.store.get(&chat_id) {
                    let header = session.header();
                    if header.parent_session.is_some()
                        || header.agent_preset.as_deref() != Some(self.chat_agent.as_str())
                    {
                        return Err(Failure::new("Chat access is forbidden.", 403));
                    }
                    self.identity
                        .authorize(&chat_id, &owner)
                        .await
                        .map_err(|error| {
                            Failure::from(karaka_transport_http::AppError::from(error))
                        })?;
                }
                let (stream, response) =
                    self.open(&chat_id, chat.after, Ends::Turn, headers.clone());
                (stream, response, Run::Attach)
            }
            Operation::Answer { event_id, outcome } => {
                // Checked before the stream opens: a stale or wrong answer
                // is a plain failure.
                self.interactions
                    .check(&event_id, &chat_id, &owner, &outcome)?;
                let (stream, response) =
                    self.open(&chat_id, chat.after, Ends::Turn, headers.clone());
                self.interactions
                    .answer(&event_id, &chat_id, &owner, &outcome)?;
                (stream, response, Run::Answer)
            }
            Operation::Cancel => {
                let (stream, response) =
                    self.open(&chat_id, chat.after, Ends::Turn, headers.clone());
                (stream, response, Run::Cancel)
            }
        };
        let routes = Arc::clone(self);
        let caller = browser.caller.clone();
        tokio::spawn(async move {
            let mut stream = stream;
            if let Err(failure) = routes.run(&mut stream, run, chat_id, owner, caller).await {
                stream.fail(&failure, &routes).await;
            }
        });
        Ok(Some(response))
    }

    /// The operation, then the catch-up and the live stream.
    async fn run(
        &self,
        stream: &mut Stream,
        run: Run,
        chat_id: SessionId,
        owner: ApplicationOwner,
        caller: BrowserCaller,
    ) -> Result<(), Failure> {
        let attach = matches!(run, Run::Attach);
        let idle_ends = matches!(run, Run::Attach | Run::Cancel);
        let duplicate = match run {
            Run::Prompt {
                request_id,
                content,
            } => match self.steer(&chat_id, &owner, &request_id, &content).await? {
                Some(duplicate) => duplicate,
                None => {
                    let address = Address::new(chat_id.clone(), owner.clone());
                    let stored = self
                        .persistence
                        .stat(&chat_id)
                        .await
                        .map_err(|error| Failure::server(error.to_string()))?;
                    if self.store.get(&chat_id).is_none() && stored.is_none() {
                        self.chats.create(&address, &self.chat_agent).await?;
                    }
                    let value = self.chats.prompt(&address, &request_id, &content).await?;
                    value["duplicate"].as_bool().unwrap_or(false)
                }
            },
            Run::Cancel => {
                let address = Address {
                    chat_id: chat_id.clone(),
                    owner: owner.clone(),
                    browser: Some(caller.clone()),
                };
                self.chats.cancel(&address).await?;
                // The runtime's cancel keeps the inbox; Stop also drops the
                // messages the turn hasn't read yet.
                if let Some(agent) = self.agents.get(&chat_id) {
                    agent.cancel(CancelCause::User);
                }
                false
            }
            Run::Attach | Run::Answer => false,
        };
        // A turn runs only in a live session; an unloaded chat is read
        // through the authorized path.
        let log = match self.store.get(&chat_id) {
            Some(session) => session.events(),
            None => {
                let address = Address {
                    chat_id: chat_id.clone(),
                    owner,
                    browser: Some(caller),
                };
                self.chats.events(&address).await?
            }
        };
        stream
            .write(&json!({ "type": "ack", "duplicate": duplicate }))
            .await;
        let after = stream.cursor;
        let since: Vec<Entry> = log
            .iter()
            .filter(|entry| entry.seq.0 as i64 > after)
            .cloned()
            .collect();
        stream.catch_up(&since).await;
        let waiting = attach
            .then(|| self.interactions.waiting(&chat_id))
            .flatten();
        if let Some(frame) = waiting {
            stream.pause(&frame).await;
        } else if idle_ends && !open_turn(&log) {
            stream.end("idle").await;
        }
        stream.follow().await;
        Ok(())
    }

    /// A prompt sent while a turn runs joins that turn at its next step:
    /// whether it was a duplicate, or `None` when no turn is open, so the
    /// prompt starts one as usual. Its images are admitted as a prompt's
    /// are, under the same chat lock. (Play This Life: `steer`.)
    async fn steer(
        &self,
        chat_id: &SessionId,
        owner: &ApplicationOwner,
        request_id: &str,
        content: &[Content],
    ) -> Result<Option<bool>, Failure> {
        let identity = &self.identity;
        let refused = |error: karaka_identity::IdentityError| {
            Failure::from(karaka_transport_http::AppError::from(error))
        };
        identity
            .with_chat_lock(chat_id, async {
                let (Some(live), Some(session)) =
                    (self.agents.get(chat_id), self.store.get(chat_id))
                else {
                    return Ok(None);
                };
                let header = session.header();
                if header.parent_session.is_some()
                    || header.agent_preset.as_deref() != Some(self.chat_agent.as_str())
                {
                    return Ok(None);
                }
                identity
                    .authorize_session(&session, owner)
                    .await
                    .map_err(refused)?;
                let events = session.events();
                // An open turn reads its inbox before it ends; once
                // `turn/end` is logged, a steer could wait for the next
                // message.
                if !open_turn(&events) {
                    return Ok(None);
                }
                let duplicate = application_state(&events)
                    .request_ids
                    .iter()
                    .any(|id| id == request_id);
                if !duplicate {
                    let content = self.chats.admit_content(&live, &session, content).await?;
                    // The turn may have ended while images were looked up.
                    let has_image = content.iter().any(|b| b.type_name() == Some("image"));
                    if has_image && !open_turn(&session.events()) {
                        return Ok(None);
                    }
                    let message = UserMessage {
                        id: random_uuid(),
                        role: UserRole::User,
                        content,
                        source: UserSource::prompt(request_id),
                        extra: Default::default(),
                    };
                    live.steer(message)
                        .map_err(|error| Failure::server(error.to_string()))?;
                }
                identity
                    .mark_ready(&session, owner)
                    .await
                    .map_err(refused)?;
                Ok(Some(duplicate))
            })
            .await
            .map_err(refused)?
    }
}

/// What a stream runs once open.
enum Run {
    Prompt {
        request_id: String,
        content: Vec<Content>,
    },
    Attach,
    Answer,
    Cancel,
}

impl Routes {
    /// The chat an interaction holds for the browser: one a `/chat`
    /// request opened, a top-level session of the chat preset, with an
    /// owner. `None` hands it on.
    async fn held(
        &self,
        chat: &SessionId,
    ) -> Result<Option<ApplicationOwner>, karaka_identity::IdentityError> {
        let opened = self
            .opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(chat);
        let Some(session) = self.store.get(chat).filter(|_| opened) else {
            return Ok(None);
        };
        let header = session.header();
        if header.parent_session.is_some()
            || header.agent_preset.as_deref() != Some(self.chat_agent.as_str())
        {
            return Ok(None);
        }
        self.identity.owner_of_session(&session).await
    }
}

impl QuestionAnswerer for Routes {
    /// (Play This Life: the prepended `user-questions/request` listener.)
    fn answer<'a>(
        &'a self,
        request: &'a QuestionRequest,
        next: AnswerNext<'a>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            let Some(agent) = &request.agent else {
                return next.run().await;
            };
            let Some(owner) = self.held(agent.id()).await.map_err(QuestionError::other)? else {
                return next.run().await;
            };
            let asked = json!({
                "agent": { "id": agent.id().as_str() },
                "questions": serde_json::to_value(&request.questions).unwrap_or(Value::Null),
            });
            let outcome = self
                .interactions
                .pause(QUESTION, agent.id(), &owner, asked, request.signal.clone())
                .await
                .map_err(QuestionError::other)?;
            serde_json::from_value(outcome).map_err(QuestionError::other)
        })
    }
}

impl ApprovalAnswerer for Routes {
    /// (Play This Life: the prepended `approval/request` listener.)
    fn answer<'a>(
        &'a self,
        request: &'a ApprovalRequest,
        next: ApprovalNext<'a>,
    ) -> ApprovalFuture<'a> {
        Box::pin(async move {
            let agent = &request.agent;
            let Some(owner) = self.held(agent.id()).await? else {
                return next.run().await;
            };
            let mut asked =
                json!({ "agent": { "id": agent.id().as_str() }, "toolName": request.tool_name });
            if let Some(reason) = &request.reason {
                asked["reason"] = json!(reason);
            }
            if let Some(call) = &request.call_id {
                asked["callId"] = json!(call);
            }
            let outcome = self
                .interactions
                .pause(APPROVAL, agent.id(), &owner, asked, request.signal.clone())
                .await?;
            Ok(serde_json::from_value(outcome)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_request_is_read_as_play_this_life_reads_it() {
        let parse = |value: Value| parse_chat_request(&value);
        assert_eq!(
            parse(json!({ "op": "attach", "chatId": "c", "after": -1 })),
            Some(ChatRequest {
                operation: Operation::Attach,
                chat_id: "c".into(),
                after: -1
            })
        );
        assert_eq!(
            parse(json!({ "op": "prompt", "chatId": "c", "after": 4, "requestId": "r", "content": [] }))
                .unwrap()
                .operation,
            Operation::Prompt {
                request_id: "r".into(),
                content: json!([])
            }
        );
        assert!(matches!(
            parse(json!({ "op": "answer", "chatId": "c", "after": 0, "eventId": "e" }))
                .unwrap()
                .operation,
            Operation::Answer { .. }
        ));
        for bad in [
            json!({ "op": "attach", "chatId": "c" }),
            json!({ "op": "attach", "chatId": "c", "after": -2 }),
            json!({ "op": "attach", "chatId": "c", "after": 1.5 }),
            json!({ "op": "attach", "chatId": "", "after": 0 }),
            json!({ "op": "attach", "chatId": "c".repeat(129), "after": 0 }),
            json!({ "op": "attach", "chatId": "c", "after": 0, "extra": 1 }),
            json!({ "op": "prompt", "chatId": "c", "after": 0, "requestId": "r", "content": "hi" }),
            json!({ "op": "prompt", "chatId": "c", "after": 0, "content": [] }),
            json!({ "op": "answer", "chatId": "c", "after": 0, "eventId": "" }),
            json!({ "op": "follow", "chatId": "c", "after": 0 }),
            json!([]),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
    }
}
