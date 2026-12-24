//! Images in the browser's prompts, on a whole runtime: what the
//! application is asked to admit, and a prompt sent while a turn runs, which
//! keeps its images or is refused, as one that starts a turn is. (Karaka's
//! own.)

#[path = "../../karaka-transport-http/tests/common/mod.rs"]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Answer, ORIGIN, Options, Photos, SEES, Server, part, photo, png, start};
use karaka_attachment::{AttachmentError, AttachmentErrorKind, ImageLimits};
use karaka_delegated_access::{BODY_LIMIT, DelegatedAccessConfig, DelegatedAccessPlugin};
use karaka_jws::SigningKey;
use karaka_model::{Block, ModelRegistry};
use karaka_server_auth::token::Signer;
use karaka_server_auth::{ServiceCredentialsPlugin, ServiceTokens};
use karaka_session::{Session, SessionId, SessionStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// What the application was asked to admit, in order.
type Asked = Arc<Mutex<Vec<Value>>>;

/// The application's admission: it admits every prompt, with one grant.
async fn admission() -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/admission", listener.local_addr().unwrap());
    let asked = Asked::default();
    let kept = Arc::clone(&asked);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            // The body is JSON, which ends as its object does.
            let mut request = Vec::new();
            while !request.ends_with(b"}}") {
                let read = socket.read_buf(&mut request).await.unwrap();
                assert!(read > 0, "the request broke off");
            }
            let request = String::from_utf8(request).unwrap();
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            kept.lock()
                .unwrap()
                .push(serde_json::from_str(body).unwrap());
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
    (url, asked)
}

async fn server(photos: Option<&Arc<Photos>>) -> (Server, Asked) {
    let (url, asked) = admission().await;
    let config = json!({ "applicationId": "app", "admissionUrl": url,
                         "origins": [ORIGIN], "chatAgentId": "main" });
    let config = DelegatedAccessConfig::from_json(config.as_object().unwrap()).unwrap();
    let key = SigningKey::from_pkcs8_der(&SigningKey::generate_pkcs8().unwrap()).unwrap();
    let signer = Signer::new("karaka-1", key);
    let tokens = ServiceTokens::new(Some("local"), Some(signer), Vec::new()).unwrap();
    let server = start(Options {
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
    (server, asked)
}

async fn post(server: &Server, path: &str, body: &Value) -> Answer {
    let token = format!("Bearer {}", server.signer.token("user", "chat", 60));
    let headers = [
        ("Origin", ORIGIN),
        ("Authorization", token.as_str()),
        ("Content-Type", "application/json"),
    ];
    let path = format!("/karaka/browser/{path}");
    server
        .with_headers("POST", &path, &body.to_string(), &headers)
        .await
}

async fn chat(server: &Server, request: &str, content: Value) -> Answer {
    let body = json!({ "op": "prompt", "chatId": "chat", "after": -1, "requestId": request,
                       "content": content });
    post(server, "chat", &body).await
}

/// The frames of one `/chat` prompt, once its stream has ended.
async fn prompt(server: &Server, request: &str, content: Value) -> Vec<Value> {
    let answer = chat(server, request, content).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    answer
        .body
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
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

/// On both routes that ask it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_application_admits_a_photos_facts_and_never_its_data() {
    let photos = Photos::new(ImageLimits::default());
    let (server, asked) = server(Some(&photos)).await;
    let _ = script(&server, &["One.", "Two."]);
    let mut named = part(&png(1, 300_000, 40, 30));
    named["name"] = json!("/sdcard/cat.png");
    let content = json!([text("look"), named]);

    prompt(&server, "r1", content.clone()).await;
    let body = json!({ "chatId": "chat", "requestId": "r2", "content": content, "extra": 1 });
    let answer = post(&server, "applicationPrompt", &body).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    server.idle("chat").await;

    let image = &session(&server).images()[0];
    let admitted = json!([text("look"), {
        "type": "image", "attachmentId": image.attachment_id, "mediaType": "image/png",
        "bytes": 300_000, "width": 40, "height": 30, "name": "cat.png" }]);
    let call = |body: Value| json!({ "method": "applicationPrompt", "body": body });
    assert_eq!(
        *asked.lock().unwrap(),
        [
            call(json!({ "chatId": "chat", "requestId": "r1", "content": admitted })),
            // The rest of this one is the application's to check.
            call(json!({ "chatId": "chat", "requestId": "r2", "content": admitted, "extra": 1 })),
        ]
    );
    assert_eq!(session(&server).images().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_photo_never_reaches_the_application() {
    let limits = ImageLimits {
        max_image_bytes: 300_000,
        max_images_per_message: 2,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits);
    let (server, asked) = server(Some(&photos)).await;
    let invalid = "session/attachment-invalid";
    let bad = "gateway/bad-request";
    let mut not_base64 = photo(1);
    not_base64["data"] = json!("eA=");
    let large = part(&png(1, 300_001, 4, 3));
    for (content, status, code, message) in [
        (
            json!([not_base64]),
            400,
            invalid,
            "Image upload is not canonical base64.",
        ),
        (
            json!([large]),
            400,
            invalid,
            "An image can be at most 300 KB.",
        ),
        (
            json!([photo(1), photo(2), photo(3)]),
            400,
            invalid,
            "A message can have at most 2 images.",
        ),
        (json!([]), 400, bad, "Invalid chat request."),
        (
            json!([{ "type": "image" }]),
            400,
            bad,
            "Invalid chat request.",
        ),
        (
            json!([text(&"x".repeat(BODY_LIMIT))]),
            413,
            bad,
            "Request is too large.",
        ),
        (
            json!([part(&png(1, 900_000, 4, 3))]),
            413,
            bad,
            "The images in a message can add up to at most 600 KB.",
        ),
    ] {
        let error = json!({ "ok": false,
                            "error": { "code": code, "message": message, "details": {} } });
        let answer = chat(&server, "r1", content.clone()).await;
        assert_eq!((answer.status, answer.json()), (status, error.clone()));
        let body = json!({ "chatId": "chat", "requestId": "r1", "content": content });
        let answer = post(&server, "applicationPrompt", &body).await;
        assert_eq!((answer.status, answer.json()), (status, error));
    }
    for body in [json!([]), json!("x"), json!(null)] {
        let answer = post(&server, "applicationPrompt", &body).await;
        assert_eq!(answer.status, 400, "{answer:?}");
    }
    assert_eq!(*asked.lock().unwrap(), Vec::<Value>::new());
    assert_eq!(photos.saves(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_prompt_keeps_its_image() {
    let photos = Photos::new(ImageLimits::default());
    let (server, _) = server(Some(&photos)).await;
    let release = script(&server, &["First.", "Seen."]);
    let data = png(1, 100, 4, 3);
    let steer = async {
        called(&server, 1).await;
        let content = json!([text("look"), part(&data)]);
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
            if image.bytes.as_ref().is_some_and(|bytes| bytes.data == data)),
        "{blocks:?}"
    );

    // Repeated, it is a duplicate before anything is saved.
    assert_eq!(photos.saves(), 1);
    let again = prompt(&server, "r2", json!([photo(9)])).await;
    assert_eq!(again[0], json!({ "type": "ack", "duplicate": true }));
    assert_eq!(photos.saves(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_image_that_cant_be_kept_is_refused_and_logs_nothing() {
    let limits = ImageLimits {
        max_images_per_chat: 1,
        ..ImageLimits::default()
    };
    let full = "A chat can have at most 1 image, and this one has 1. Start a new chat to send \
                more.";
    let failing = Photos::new(limits);
    let failure = AttachmentError::new(AttachmentErrorKind::WriteFailed, "private");
    *failing.failure.lock().unwrap() = Some(failure);
    for (photos, first, code, message) in [
        (
            Photos::new(limits),
            photo(1),
            "session/attachment-invalid",
            full,
        ),
        (
            failing,
            text("hi"),
            "session/attachment-unavailable",
            "The assistant is temporarily unavailable.",
        ),
    ] {
        let (server, _) = server(Some(&photos)).await;
        let release = script(&server, &["First.", "Next."]);
        let steer = async {
            called(&server, 1).await;
            let before = session(&server).events();
            let frames = prompt(&server, "r2", json!([text("look"), photo(2)])).await;
            assert_eq!(
                frames,
                [json!({ "type": "error", "error": {
                    "code": code, "message": message, "details": {} } })]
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

/// Saving outlives the turn, so the prompt starts a turn of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_whose_turn_ends_while_its_photo_is_saved_starts_another() {
    let photos = Photos::new(ImageLimits::default());
    let (server, _) = server(Some(&photos)).await;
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
        tokio::join!(prompt(&server, "r2", json!([photo(1)])), end_the_turn).0
    };
    let (_, frames) = tokio::join!(prompt(&server, "r1", json!([text("hi")])), steer);
    assert_eq!(frames[0], json!({ "type": "ack", "duplicate": false }));
    assert_eq!(turns(&server), 2);
    assert_eq!(session(&server).images().len(), 1);
}
