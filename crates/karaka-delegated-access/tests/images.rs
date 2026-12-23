//! Images in the browser chat, and the authority they are read under, on a
//! whole runtime: a prompt sent while a turn runs keeps its images or is
//! refused, as one that starts a turn is. (Karaka's own.)

#[path = "../../karaka-transport-http/tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{ORIGIN, Options, Photos, SEES, Server, scratch, start, with};
use karaka_attachment::ImageLimits;
use karaka_delegated_access::{DelegatedAccessConfig, DelegatedAccessPlugin, Grants};
use karaka_identity::{ApplicationId, ApplicationOwner, TenantId, UserId};
use karaka_jws::SigningKey;
use karaka_model::{Block, ModelRegistry};
use karaka_server_auth::token::Signer;
use karaka_server_auth::{ChatAuthority, ServiceCredentialsPlugin, ServiceTokens, ToolAuthority};
use karaka_session::{Session, SessionId, SessionStore};
use karaka_session_persistence::DurableSessions;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// The application's admission: it admits every prompt, with one grant.
async fn admission() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/admission", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            // The body is JSON, which ends as its object does.
            let mut request = Vec::new();
            while !request.ends_with(b"}}") {
                let read = socket.read_buf(&mut request).await.unwrap();
                assert!(read > 0, "the request broke off");
            }
            let answer = json!({
                "owner": { "applicationId": "app", "tenantId": "tenant", "userId": "user" },
                "grant": "grant-1", "expiresAt": 9_000_000_000_000_u64,
            })
            .to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                answer.len()
            );
            let answer = head + &answer;
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    url
}

async fn server(photos: Option<&Arc<Photos>>) -> Server {
    server_in(scratch(), photos).await
}

async fn server_in(root: std::path::PathBuf, photos: Option<&Arc<Photos>>) -> Server {
    let config = json!({ "applicationId": "app", "admissionUrl": admission().await,
                         "origins": [ORIGIN], "chatAgentId": "main" });
    let config = DelegatedAccessConfig::from_json(config.as_object().unwrap()).unwrap();
    let key = SigningKey::from_pkcs8_der(&SigningKey::generate_pkcs8().unwrap()).unwrap();
    let signer = Signer::new("karaka-1", key);
    let tokens = ServiceTokens::new(Some("local"), Some(signer), Vec::new()).unwrap();
    let server = start(Options {
        root,
        default_model: SEES,
        plugins: vec![
            Box::new(ServiceCredentialsPlugin::with(Arc::new(tokens))),
            Box::new(DelegatedAccessPlugin::new(config)),
        ],
        ..Options::default()
    })
    .await;
    if let Some(photos) = photos {
        let models = server.runtime.get::<ModelRegistry>();
        models.set_attachments(Arc::clone(photos) as _).unwrap();
    }
    server
}

/// The frames of one `/chat` prompt, once its stream has ended.
async fn prompt(server: &Server, request: &str, content: Value) -> Vec<Value> {
    let body = json!({ "op": "prompt", "chatId": "chat", "after": -1, "requestId": request,
                       "content": content });
    let token = format!("Bearer {}", server.signer.token("user", "chat", 60));
    let headers = [
        ("Origin", ORIGIN),
        ("Authorization", token.as_str()),
        ("Content-Type", "application/json"),
    ];
    let answer = server
        .with_headers("POST", "/karaka/browser/chat", &body.to_string(), &headers)
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    answer
        .body
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn image(id: &str) -> Value {
    json!({ "type": "image", "attachmentId": id })
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn session(server: &Server) -> Session {
    let store = server.runtime.get::<SessionStore>();
    store.get(&SessionId::new("chat")).unwrap()
}

fn turns(server: &Server) -> usize {
    let events = session(server).events();
    let starts = events
        .iter()
        .filter(|entry| entry.event.event_type() == "turn/start");
    starts.count()
}

/// Has the model answer `replies`, the first once the returned sender is
/// used.
fn script(server: &Server, replies: &[&str]) -> oneshot::Sender<()> {
    let queued = &server.model.replies;
    let replies = replies.iter().map(|reply| (*reply).to_owned());
    queued.lock().unwrap().extend(replies);
    let (release, held) = oneshot::channel();
    *server.model.hold.lock().unwrap() = Some(held);
    release
}

/// Waits until the model has been called `calls` times.
async fn called(server: &Server, calls: usize) {
    for _ in 0..500 {
        if server.model.requests.lock().unwrap().len() >= calls {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the model wasn't called {calls} times");
}

fn seen(server: &Server, call: usize) -> Vec<Block> {
    let requests = server.model.requests.lock().unwrap();
    let messages = requests[call].messages.iter();
    messages
        .flat_map(|message| message.content.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_prompt_keeps_its_image() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[("p1", 1)]);
    let server = server(Some(&photos)).await;
    let release = script(&server, &["First.", "Seen."]);
    let steer = async {
        called(&server, 1).await;
        let content = json!([text("look"), image("p1")]);
        let release = async {
            while session(&server).images().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            release.send(()).unwrap();
        };
        tokio::join!(prompt(&server, "r2", content), release).0
    };
    let (_, steered) = tokio::join!(prompt(&server, "r1", json!([text("hi")])), steer);
    assert_eq!(steered[0], json!({ "type": "ack", "duplicate": false }));
    assert_eq!(turns(&server), 1);
    let blocks = seen(&server, 1);
    let at = blocks
        .iter()
        .position(|block| *block == Block::Text("look".into()))
        .unwrap();
    assert!(
        matches!(&blocks[at + 1], Block::Image(image)
            if image.reference.attachment_id == "p1" && image.bytes.is_some()),
        "{blocks:?}"
    );

    // Repeated, it is a duplicate before anything is looked up.
    assert_eq!(photos.lookups(), 1);
    let again = prompt(&server, "r2", json!([image("gone")])).await;
    assert_eq!(again[0], json!({ "type": "ack", "duplicate": true }));
    assert_eq!(photos.lookups(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_image_that_cant_be_used_is_refused_and_logs_nothing() {
    let limits = ImageLimits {
        max_images_per_chat: 1,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits, "chat", &[("p1", 1), ("p2", 1)]);
    let gone = "An image in this message is no longer available. Attach it again.";
    let full = "A chat can have at most 1 image, and this one has 1. Start a new chat to send \
                more.";
    let unavailable = "Image attachments are unavailable";
    for (photos, first, steered, message) in [
        (Some(&photos), text("hi"), "gone", gone),
        (Some(&photos), image("p1"), "p2", full),
        (None, text("hi"), "p1", unavailable),
    ] {
        let server = server(photos).await;
        let release = script(&server, &["First.", "Next."]);
        let steer = async {
            called(&server, 1).await;
            let before = session(&server).events();
            let frames = prompt(&server, "r2", json!([text("look"), image(steered)])).await;
            assert_eq!(
                frames,
                [json!({ "type": "error", "error": {
                    "code": "session/attachment-invalid", "message": message, "details": {} } })]
            );
            assert_eq!(session(&server).events(), before);
            release.send(()).unwrap();
        };
        let (frames, ()) = tokio::join!(prompt(&server, "r1", json!([first])), steer);
        // The turn it would have joined ends as it was going to, and the
        // chat takes the next prompt, the refused request's id included.
        assert_eq!(
            frames.last().unwrap(),
            &json!({ "type": "end", "reason": "turn" })
        );
        let next = prompt(&server, "r2", json!([text("never mind")])).await;
        assert_eq!(next[0], json!({ "type": "ack", "duplicate": false }));
        assert_eq!(turns(&server), 2);
    }
}

/// The lookup outlives the turn, so the prompt starts a turn of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_whose_turn_ends_during_the_lookup_starts_another() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[("p1", 1)]);
    let server = server(Some(&photos)).await;
    let release = script(&server, &["First.", "Seen."]);
    let (began, begun) = oneshot::channel();
    let (answer, held) = oneshot::channel();
    *photos.hold.lock().unwrap() = Some((began, held));
    let steer = async {
        called(&server, 1).await;
        let end_the_turn = async {
            begun.await.unwrap();
            release.send(()).unwrap();
            server.idle("chat").await;
            answer.send(()).unwrap();
        };
        tokio::join!(prompt(&server, "r2", json!([image("p1")])), end_the_turn).0
    };
    let (_, frames) = tokio::join!(prompt(&server, "r1", json!([text("hi")])), steer);
    assert_eq!(frames[0], json!({ "type": "ack", "duplicate": false }));
    assert_eq!(turns(&server), 2);
    assert_eq!(session(&server).images().len(), 1);
}

fn owner(user: &str) -> ApplicationOwner {
    ApplicationOwner {
        application_id: ApplicationId::new("app"),
        tenant_id: TenantId::new("tenant"),
        user_id: UserId::new(user),
    }
}

/// A grant of `user`'s chat, good until `until` (milliseconds).
fn grant(server: &Server, user: &str, chat: &str, request: &str, until: u64) {
    let admitted = json!({ "grant": format!("{user}-{request}"), "expiresAt": until });
    server
        .runtime
        .get::<Grants>()
        .save(
            &owner(user),
            chat,
            request,
            admitted.as_object().unwrap(),
            0,
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chats_authority_is_its_owners_newest_grant() {
    const LATER: u64 = 9_000_000_000_000;
    let root = scratch();
    let first = server_in(root.clone(), None).await;
    for (user, chat) in [("user", "chat"), ("memory:user", "worker")] {
        let body = json!({ "tenantId": "tenant", "userId": user, "agentId": "main",
                           "chatId": chat });
        assert_eq!(first.post("/api/chats", &body).await.status, 201);
    }
    let authority = first.runtime.get::<dyn ChatAuthority>();
    assert_eq!(authority.chat_authority("chat").await, Ok(None));

    let good = |grant: &str| {
        Ok(Some(ToolAuthority {
            application_id: "app".into(),
            grant: grant.into(),
        }))
    };
    grant(&first, "user", "chat", "r1", LATER);
    grant(&first, "user", "chat", "r2", LATER);
    // Expired, another user's, and a worker's.
    grant(&first, "user", "chat", "r3", 1);
    grant(&first, "other", "chat", "r4", LATER);
    grant(&first, "memory:user", "worker", "r5", LATER);
    assert_eq!(authority.chat_authority("chat").await, good("user-r2"));
    assert_eq!(authority.chat_authority("worker").await, Ok(None));
    assert_eq!(authority.chat_authority("nobody's").await, Ok(None));

    // A restart forgets the grants. The next prompt brings one.
    let durable = first.runtime.get::<DurableSessions>();
    durable.close().await.unwrap();
    let second = server_in(root, None).await;
    let authority = second.runtime.get::<dyn ChatAuthority>();
    assert_eq!(authority.chat_authority("chat").await, Ok(None));
    let body = with(json!({ "agentId": "main", "chatId": "chat" }));
    assert_eq!(second.post("/api/chats", &body).await.status, 201);
    assert_eq!(authority.chat_authority("chat").await, Ok(None));
    grant(&second, "user", "chat", "r6", LATER);
    assert_eq!(authority.chat_authority("chat").await, good("user-r6"));
}
