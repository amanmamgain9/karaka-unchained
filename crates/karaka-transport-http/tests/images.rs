//! Prompts with images, over the routes: what is saved and logged, every
//! refusal, which does neither, and how large a request may be.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{
    Answer, CREDENTIAL, Options, Photos, SEES, Server, browser, part, photo, png, start, with,
};
use karaka_attachment::{AttachmentError, AttachmentErrorKind, ImageLimits};
use karaka_model::{Block, ModelRegistry};
use karaka_session::{
    Seq, Session, SessionEvent, SessionId, SessionStore, SurfaceIntent, SurfaceOp, UserMessage,
    UserSource,
};
use karaka_transport_http::TransportConfig;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// A server whose chat `chat` keeps `photos`, and whose model reads images.
async fn server(photos: &Arc<Photos>) -> Server {
    server_with(photos, SEES).await
}

async fn server_with(photos: &Arc<Photos>, model: &'static str) -> Server {
    let server = start(Options {
        default_model: model,
        browser: Some(browser()),
        ..Options::default()
    })
    .await;
    attach(&server, photos).await;
    server
}

async fn attach(server: &Server, photos: &Arc<Photos>) {
    server
        .runtime
        .get::<ModelRegistry>()
        .set_attachments(Arc::clone(photos) as _)
        .unwrap();
    let created = json!({ "agentId": "main", "chatId": "chat" });
    assert_eq!(server.post("/api/chats", &with(created)).await.status, 201);
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

async fn prompt(server: &Server, request: &str, content: Value) -> Answer {
    let body = with(json!({ "requestId": request, "content": content }));
    server.post("/api/chats/chat/messages", &body).await
}

/// A prompt the scripted model answers, once its turn is over.
async fn answered(server: &Server, request: &str, content: Value) {
    let replies = &server.model.replies;
    replies.lock().unwrap().push_back("Seen.".into());
    let answer = prompt(server, request, content).await;
    assert_eq!(answer.status, 202, "{answer:?}");
    server.idle("chat").await;
}

/// The refusal of a prompt that must log nothing.
async fn refused(server: &Server, content: Value) -> (u16, String) {
    let session = session(server);
    let before = session.events();
    let answer = prompt(server, "refused", content).await;
    assert_eq!(session.events(), before);
    let message = answer.json()["message"].as_str().unwrap().to_owned();
    (answer.status, message)
}

fn session(server: &Server) -> Session {
    let store = server.runtime.get::<SessionStore>();
    store.get(&SessionId::new("chat")).unwrap()
}

/// The blocks of the chat's first message, in the model's last request.
fn sent(server: &Server) -> Vec<Block> {
    let requests = server.model.requests.lock().unwrap();
    requests.last().unwrap().messages[0].content.clone()
}

/// The id a photo gets.
fn id(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompts_images_are_saved_and_logged_by_reference_in_their_places() {
    let photos = Photos::new(ImageLimits::default());
    let server = server(&photos).await;
    let (one, two) = (png(1, 100, 4, 3), png(2, 200, 5, 6));
    let mut named = part(&two);
    named["name"] = json!("C:\\holiday\\two.png");
    let content = json!([named, text("then"), part(&one), part(&two)]);
    answered(&server, "r1", content).await;
    let logged = session(&server)
        .events()
        .into_iter()
        .find_map(|entry| match entry.event {
            SessionEvent::UserMessage { message, .. } => Some(message),
            _ => None,
        })
        .unwrap();
    let reference = |data: &[u8], width: u32, height: u32| {
        json!({ "type": "image", "attachment": {
            "attachmentId": id(data), "mediaType": "image/png", "bytes": data.len(),
            "width": width, "height": height } })
    };
    let mut first = reference(&two, 5, 6);
    first["attachment"]["name"] = json!("two.png");
    assert_eq!(
        serde_json::to_value(&logged.content).unwrap(),
        json!([
            first,
            text("then"),
            reference(&one, 4, 3),
            reference(&two, 5, 6)
        ])
    );
    // The model got the bytes, and the history holds none.
    let bytes = |block: &Block| match block {
        Block::Image(image) => image.bytes.as_ref().map(|bytes| bytes.data.clone()),
        _ => None,
    };
    assert_eq!(
        sent(&server).iter().map(bytes).collect::<Vec<_>>(),
        [
            Some(two.clone()),
            None,
            Some(one.clone()),
            Some(two.clone())
        ]
    );
    let history = server
        .post("/api/chats/chat/history", &with(json!({})))
        .await;
    assert!(history.body.contains(&id(&two)), "{history:?}");
    assert!(!history.body.contains(part(&two)["data"].as_str().unwrap()));

    // The same request id again is answered with nothing saved.
    assert_eq!(photos.saves(), 3);
    let again = prompt(&server, "r1", json!([photo(9)])).await;
    assert_eq!(again.json()["duplicate"], true);
    assert_eq!(photos.saves(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_prompt_never_reaches_the_photos() {
    let photos = Photos::new(ImageLimits::default());
    // Nor does it matter that the model reads only text.
    let server = server_with(&photos, "chat").await;
    answered(&server, "r1", json!([text("one"), text("two")])).await;
    assert_eq!(
        sent(&server),
        [Block::Text("one".into()), Block::Text("two".into())]
    );
    assert_eq!(photos.saves(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_photo_that_cant_be_used_is_refused_with_its_reason_and_not_saved() {
    let limits = ImageLimits {
        max_image_bytes: 25_000,
        max_image_dimension: 100,
        max_images_per_message: 3,
        max_chat_image_bytes: 30_000,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits);
    let server = server(&photos).await;
    let with_data = |data: &str| {
        let mut part = photo(1);
        part["data"] = json!(data);
        part
    };
    let mut mislabelled = photo(1);
    mislabelled["mediaType"] = json!("image/jpeg");
    let not_whole = "This isn't a whole PNG, JPEG, WebP or GIF image.";
    let side = "An image can be at most 100 pixels on each side.";
    for (content, message) in [
        (
            json!([with_data("eA=")]),
            "Image upload is not canonical base64.",
        ),
        (
            json!([with_data("eB==")]),
            "Image upload is not canonical base64.",
        ),
        (json!([with_data("eA==")]), not_whole),
        (
            json!([text("look"), part(&png(1, 100, 4, 3)[..99])]),
            not_whole,
        ),
        (json!([part(&png(1, 100, 0, 3))]), not_whole),
        (
            json!([mislabelled]),
            "The image was sent as image/jpeg, but it is image/png.",
        ),
        (
            json!([part(&png(1, 25_001, 101, 3))]),
            "An image can be at most 25 KB.",
        ),
        (json!([part(&png(1, 100, 101, 1))]), side),
        (json!([photo(1), part(&png(1, 100, 1, 101))]), side),
        // Before any of them is looked at.
        (
            json!([with_data("eA="), photo(1), photo(2), photo(3)]),
            "A message can have at most 3 images.",
        ),
        (
            json!([part(&png(1, 25_000, 4, 3)), part(&png(2, 5_001, 4, 3))]),
            "The images in a chat can add up to at most 30 KB. Start a new chat to send more.",
        ),
    ] {
        assert_eq!(refused(&server, content).await, (400, message.to_owned()));
    }
    assert_eq!(photos.saves(), 0);
    // The chat still works, at each limit exactly, the id refused before
    // included.
    let content = json!([part(&png(1, 25_000, 100, 100)), part(&png(2, 5_000, 4, 3))]);
    answered(&server, "refused", content).await;
    assert_eq!(session(&server).images().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_without_images_and_a_runtime_without_photos_refuse_them() {
    let photos = Photos::new(ImageLimits::default());
    let blind = server_with(&photos, "chat").await;
    let model = "Model \"chat\" does not support image input.";
    assert_eq!(
        refused(&blind, json!([photo(1)])).await,
        (400, model.to_owned())
    );
    assert_eq!(photos.saves(), 0);

    let none = start(Options::default()).await;
    let created = json!({ "agentId": "main", "chatId": "chat" });
    none.post("/api/chats", &with(created)).await;
    assert_eq!(
        refused(&none, json!([photo(1)])).await,
        (400, "Image attachments are unavailable".into())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_photo_that_cant_be_saved_is_the_servers_failure() {
    let photos = Photos::new(ImageLimits::default());
    let server = server(&photos).await;
    let failure = AttachmentError::new(AttachmentErrorKind::WriteFailed, "private");
    *photos.failure.lock().unwrap() = Some(failure);
    assert_eq!(
        refused(&server, json!([photo(1)])).await,
        (503, "Images are unavailable".to_owned())
    );
    // The same prompt goes through once the disk is back.
    *photos.failure.lock().unwrap() = None;
    answered(&server, "refused", json!([photo(1)])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chats_limit_counts_what_the_model_would_see() {
    let limits = ImageLimits {
        max_images_per_chat: 2,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits);
    let server = server(&photos).await;
    answered(&server, "r1", json!([photo(1), photo(2)])).await;
    let full = "A chat can have at most 2 images, and this one has 2. Start a new chat to send \
                more.";
    let third = png(3, 100, 4, 3);
    assert_eq!(
        refused(&server, json!([part(&third)])).await,
        (400, full.to_owned())
    );
    assert_eq!(photos.saves(), 2);
    // Text goes on.
    answered(&server, "r2", json!([text("and?")])).await;

    // A compaction takes the first message out of the history. The log still
    // has it.
    let session = session(&server);
    let first = session
        .events()
        .into_iter()
        .find(|entry| entry.event.event_type() == "user/message")
        .unwrap()
        .seq;
    replace(&session, first, "summary");
    answered(&server, "r3", json!([part(&third)])).await;
    let left: Vec<String> = session
        .images()
        .into_iter()
        .map(|image| image.attachment_id)
        .collect();
    assert_eq!(left, [id(&third)]);
}

/// Puts a summary in the place of the surface node `seq`.
fn replace(session: &Session, seq: Seq, summary: &str) {
    let message = UserMessage::text(summary, UserSource::Other(json!({ "kind": "x" })), summary);
    session
        .append(SessionEvent::UserMessage {
            message,
            surface: SurfaceIntent {
                op: SurfaceOp::Replace {
                    start: seq,
                    end: seq,
                },
                sources: vec![seq],
            },
        })
        .unwrap();
}

/// The first prompt's photo is still being saved when the second arrives.
/// The second waits for the chat's lock, then counts the first's image,
/// queued or logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_prompts_at_once_dont_pass_a_chats_limit_together() {
    let limits = ImageLimits {
        max_images_per_chat: 1,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits);
    let server = server(&photos).await;
    let replies = &server.model.replies;
    replies.lock().unwrap().push_back("Seen.".into());
    let (began, begun) = oneshot::channel();
    let (answer, held) = oneshot::channel();
    *photos.hold.lock().unwrap() = Some((began, held));
    let first = prompt(&server, "r1", json!([photo(1)]));
    let second = async {
        begun.await.unwrap();
        let release = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(photos.saves(), 1);
            answer.send(()).unwrap();
        };
        tokio::join!(prompt(&server, "r2", json!([photo(2)])), release).0
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!((first.status, second.status), (202, 400));
    assert_eq!(
        second.json()["message"],
        "A chat can have at most 1 image, and this one has 1. Start a new chat to send more."
    );
    server.idle("chat").await;
    assert_eq!(session(&server).images().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_browser_sends_a_photo_and_is_told_why_one_is_refused() {
    let photos = Photos::new(ImageLimits::default());
    let server = server(&photos).await;
    let token = server.signer.token("user", "chat", 60);
    let mut mislabelled = photo(1);
    mislabelled["mediaType"] = json!("image/webp");
    let body = |part: Value| json!({ "chatId": "chat", "requestId": "r1", "content": [part] });
    let answer = server
        .browser("applicationPrompt", &body(mislabelled), &token)
        .await;
    assert_eq!(answer.status, 400, "{answer:?}");
    assert_eq!(
        answer.json()["error"],
        json!({ "code": "session/attachment-invalid", "details": {},
                "message": "The image was sent as image/webp, but it is image/png." })
    );
    let replies = &server.model.replies;
    replies.lock().unwrap().push_back("Seen.".into());
    let answer = server
        .browser("applicationPrompt", &body(photo(1)), &token)
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    server.idle("chat").await;
    assert_eq!(session(&server).images().len(), 1);
}

/// A body may have photos on top of the ordinary limit, and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_photos_may_make_a_request_larger() {
    let limits = ImageLimits {
        max_image_bytes: 1_600_000,
        max_images_per_message: 2,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits);
    let server = start(Options {
        default_model: SEES,
        browser: Some(browser()),
        config: TransportConfig {
            path: "/api".into(),
            max_body_bytes: 2_000,
            ..TransportConfig::default()
        },
        ..Options::default()
    })
    .await;
    attach(&server, &photos).await;
    let both = json!([
        part(&png(1, 1_600_000, 4, 3)),
        part(&png(2, 1_600_000, 4, 3))
    ]);
    answered(&server, "r1", both.clone()).await;

    let long = "x".repeat(2_001);
    let small = json!(vec![0; 1_500]);
    let mut long_name = photo(3);
    long_name["name"] = json!(long);
    for content in [
        json!([text(&long)]),
        json!([text(&long), photo(3)]),
        json!([long_name]),
        json!([{ "type": "text", "text": "x", "data": long }]),
        small,
    ] {
        let refusal = refused(&server, content.clone()).await;
        assert_eq!(refusal, (400, "Invalid request".to_owned()), "{content}");
    }
    // Only a prompt has photos.
    let answer = server.post("/api/chats/chat/history", &both).await;
    assert_eq!(answer.status, 400);

    let too_large = "The images in a message can add up to at most 3.2 MB.";
    let three = json!([both[0], both[1], both[0]]);
    assert_eq!(
        refused(&server, three.clone()).await,
        (413, too_large.into())
    );
    let body = json!({ "chatId": "chat", "requestId": "r", "content": three });
    let token = server.signer.token("user", "chat", 60);
    let answer = server.browser("applicationPrompt", &body, &token).await;
    assert_eq!(answer.status, 413);
    assert_eq!(
        answer.json()["error"],
        json!({ "code": "gateway/bad-request", "message": too_large, "details": {} })
    );
    assert_eq!(photos.saves(), 2);
}

/// Sends the head of a prompt of `length` bytes, and the first `sent`.
async fn begin(server: &Server, credential: &str, length: usize, sent: usize) -> TcpStream {
    let mut socket = TcpStream::connect(("127.0.0.1", server.port))
        .await
        .unwrap();
    let head = format!(
        "POST /api/chats/chat/messages HTTP/1.1\r\nHost: x\r\nAuthorization: {credential}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    // The server stops reading a body that has to wait.
    let body = vec![b' '; sent];
    let _ = tokio::time::timeout(Duration::from_millis(500), socket.write_all(&body)).await;
    socket
}

/// The status answered, if that is within a second.
async fn status(socket: &mut TcpStream) -> Option<String> {
    let mut head = [0; 12];
    let read = socket.read_exact(&mut head);
    let read = tokio::time::timeout(Duration::from_secs(1), read).await;
    read.ok()?.ok()?;
    Some(String::from_utf8_lossy(&head[9..]).into_owned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_body_is_read_only_for_a_verified_sender_and_four_at_once() {
    const LENGTH: usize = 3_000_000;
    let photos = Photos::new(ImageLimits::default());
    let server = server(&photos).await;
    // Refused by its head alone.
    let mut stranger = begin(&server, "Bearer wrong", LENGTH, 0).await;
    assert_eq!(status(&mut stranger).await.as_deref(), Some("401"));

    // Four large ones, unfinished, take all the room.
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(begin(&server, CREDENTIAL, LENGTH, 2_000_000).await);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let content = json!([part(&png(1, 2_000_000, 4, 3))]);
    let replies = &server.model.replies;
    replies.lock().unwrap().push_back("Seen.".into());
    let fifth = prompt(&server, "r1", content);
    tokio::pin!(fifth);
    let waited = tokio::time::timeout(Duration::from_millis(500), &mut fifth).await;
    assert!(waited.is_err(), "{waited:?}");
    // A small one needs none.
    assert_eq!(
        refused(&server, json!([])).await,
        (400, "Invalid request".to_owned())
    );
    // One that goes away gives its room back.
    held.pop();
    let answer = tokio::time::timeout(Duration::from_secs(20), fifth).await;
    assert_eq!(answer.unwrap().status, 202);
}
