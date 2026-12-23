//! Prompts with images, over the routes: what is looked up, what is logged,
//! and every refusal, which logs nothing. (Karaka's own: dsh's prompts carry
//! the images themselves.)

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Answer, Options, Photos, SEES, Server, browser, start, with};
use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, ImageLimits, ImageMediaType, ImageRef,
};
use karaka_model::{Block, ModelRegistry};
use karaka_session::{
    Seq, Session, SessionEvent, SessionId, SessionStore, SurfaceIntent, SurfaceOp, UserMessage,
    UserSource,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// A server whose chat `chat` can use `photos`, and whose model reads
/// images.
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
    server
        .runtime
        .get::<ModelRegistry>()
        .set_attachments(Arc::clone(photos) as _)
        .unwrap();
    let created = json!({ "agentId": "main", "chatId": "chat" });
    assert_eq!(server.post("/api/chats", &with(created)).await.status, 201);
    server
}

fn image(id: &str) -> Value {
    json!({ "type": "image", "attachmentId": id })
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompts_images_are_logged_by_reference_in_their_places() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[("p1", 10), ("p2", 20)]);
    let server = server(&photos).await;
    answered(
        &server,
        "r1",
        json!([image("p2"), text("then"), image("p1"), image("p2")]),
    )
    .await;
    let logged = session(&server)
        .events()
        .into_iter()
        .find_map(|entry| match entry.event {
            SessionEvent::UserMessage { message, .. } => Some(message),
            _ => None,
        })
        .unwrap();
    let reference = |id: &str, bytes: u64| {
        json!({ "type": "image", "attachment": { "attachmentId": id, "mediaType": "image/png",
                                                 "bytes": bytes, "width": 4, "height": 3 } })
    };
    assert_eq!(
        serde_json::to_value(&logged.content).unwrap(),
        json!([
            reference("p2", 20),
            text("then"),
            reference("p1", 10),
            reference("p2", 20)
        ])
    );
    // One lookup for the message, and the model got the photos' bytes.
    assert_eq!(photos.lookups(), 1);
    let bytes = |block: &Block| match block {
        Block::Image(image) => image.bytes.is_some(),
        _ => false,
    };
    assert_eq!(
        sent(&server).iter().map(bytes).collect::<Vec<_>>(),
        [true, false, true, true]
    );

    // The same request id again is answered before anything is looked up.
    let again = prompt(&server, "r1", json!([image("gone")])).await;
    assert_eq!(again.json()["duplicate"], true);
    assert_eq!(photos.lookups(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_text_prompt_never_reaches_the_photos() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[]);
    *photos.failure.lock().unwrap() = Some(AttachmentError::new(
        AttachmentErrorKind::ReadFailed,
        "never asked",
    ));
    // Nor does it matter that the model reads only text.
    let server = server_with(&photos, "chat").await;
    answered(&server, "r1", json!([text("one"), text("two")])).await;
    assert_eq!(
        sent(&server),
        [Block::Text("one".into()), Block::Text("two".into())]
    );
    assert_eq!(photos.lookups(), 0);
}

/// Each refusal comes before those after it: every prompt here would fail
/// all the later checks too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_image_is_refused_for_the_first_thing_wrong_before_any_lookup() {
    let limits = ImageLimits {
        max_images_per_message: 1,
        ..ImageLimits::default()
    };
    let inline = json!({ "type": "image", "mediaType": "image/png", "data": "eA==" });
    let too_many = json!([image("nope"), image("nope")]);

    let photos = Photos::new(limits, "chat", &[]);
    let blind = server_with(&photos, "chat").await;
    let model = "Model \"chat\" does not support image input.";
    assert_eq!(
        refused(&blind, too_many.clone()).await,
        (400, model.to_owned())
    );
    assert_eq!(
        refused(&blind, json!([inline, image("nope"), image("nope")])).await,
        (
            400,
            "Send an image as its attachmentId, not as inline data.".into()
        )
    );
    let seeing = server(&photos).await;
    assert_eq!(
        refused(&seeing, too_many.clone()).await,
        (400, "A message can have at most 1 image.".into())
    );
    assert_eq!(photos.lookups(), 0);

    // Nothing set to look one up with.
    let none = start(Options::default()).await;
    let created = json!({ "agentId": "main", "chatId": "chat" });
    none.post("/api/chats", &with(created)).await;
    for content in [too_many, json!([inline])] {
        assert_eq!(
            refused(&none, content).await,
            (400, "Image attachments are unavailable".into())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_photo_out_of_bounds_is_refused_by_the_limit_it_passes() {
    let limits = ImageLimits {
        max_image_bytes: 2_500_000,
        max_image_dimension: 100,
        max_chat_image_bytes: 3_000_000,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits, "chat", &[("whole", 2_500_000)]);
    let png = |id: &str, bytes: u64, width: u32, height: u32| {
        photos.add(
            "chat",
            ImageRef::new(id, ImageMediaType::Png, bytes, width, height),
        );
    };
    png("empty", 0, 1, 1);
    png("heavy", 2_500_001, 101, 1);
    png("wide", 1, 101, 1);
    png("tall", 1, 1, 101);
    png("edge", 1, 100, 100);
    png("half", 500_000, 1, 1);
    let server = server(&photos).await;
    let side = "An image can be at most 100 pixels on each side.";
    for (ids, message) in [
        (vec!["empty"], "bytes must be a positive integer."),
        (vec!["heavy"], "An image can be at most 2.5 MB."),
        (vec!["wide"], side),
        (vec!["edge", "tall"], side),
        (
            vec!["whole", "half", "edge"],
            "The images in a chat can add up to at most 3 MB. Start a new chat to send more.",
        ),
        (
            vec!["edge", "someone-elses"],
            "An image in this message is no longer available. Attach it again.",
        ),
    ] {
        let content = ids.iter().map(|id| image(id)).collect();
        assert_eq!(
            refused(&server, content).await,
            (400, message.to_owned()),
            "{ids:?}"
        );
    }
    // The chat still works, at each limit exactly, the id refused before
    // included.
    answered(&server, "refused", json!([image("whole"), image("half")])).await;
    assert_eq!(session(&server).images().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_lookup_is_the_servers_failure_and_keeps_its_reason() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[("p1", 1)]);
    let server = server(&photos).await;
    for (kind, status, message) in [
        (
            AttachmentErrorKind::Unavailable,
            503,
            "Images are unavailable",
        ),
        (
            AttachmentErrorKind::ReadFailed,
            500,
            "Internal server error",
        ),
    ] {
        *photos.failure.lock().unwrap() = Some(AttachmentError::new(kind, "private"));
        assert_eq!(
            refused(&server, json!([image("p1")])).await,
            (status, message.to_owned())
        );
    }
    // The same prompt goes through once the application is back.
    *photos.failure.lock().unwrap() = None;
    answered(&server, "refused", json!([image("p1")])).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chats_limit_counts_what_the_model_would_see() {
    let limits = ImageLimits {
        max_images_per_chat: 2,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits, "chat", &[("p1", 1), ("p2", 1), ("p3", 1)]);
    let server = server(&photos).await;
    answered(&server, "r1", json!([image("p1"), image("p2")])).await;
    let full = "A chat can have at most 2 images, and this one has 2. Start a new chat to send \
                more.";
    let third = json!([image("p3")]);
    assert_eq!(
        refused(&server, third.clone()).await,
        (400, full.to_owned())
    );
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
    answered(&server, "r3", third).await;
    let left: Vec<String> = session
        .images()
        .into_iter()
        .map(|image| image.attachment_id)
        .collect();
    assert_eq!(left, ["p3"]);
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

/// The first prompt's lookup is still open when the second arrives. The
/// second waits for the chat's lock, then counts the first's image, queued
/// or logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_prompts_at_once_dont_pass_a_chats_limit_together() {
    let limits = ImageLimits {
        max_images_per_chat: 1,
        ..ImageLimits::default()
    };
    let photos = Photos::new(limits, "chat", &[("p1", 1), ("p2", 1)]);
    let server = server(&photos).await;
    server
        .model
        .replies
        .lock()
        .unwrap()
        .push_back("Seen.".into());
    let (began, begun) = oneshot::channel();
    let (answer, held) = oneshot::channel();
    *photos.hold.lock().unwrap() = Some((began, held));
    let first = prompt(&server, "r1", json!([image("p1")]));
    let second = async {
        begun.await.unwrap();
        let release = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(photos.lookups.load(Ordering::Relaxed), 1);
            answer.send(()).unwrap();
        };
        tokio::join!(prompt(&server, "r2", json!([image("p2")])), release).0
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
async fn a_browser_is_told_why_its_image_is_refused() {
    let photos = Photos::new(ImageLimits::default(), "chat", &[]);
    let server = server(&photos).await;
    let token = server.signer.token("user", "chat", 60);
    let body = json!({ "chatId": "chat", "requestId": "r1", "content": [image("gone")] });
    let answer = server.browser("applicationPrompt", &body, &token).await;
    assert_eq!(answer.status, 400, "{answer:?}");
    assert_eq!(
        answer.json()["error"],
        json!({ "code": "session/attachment-invalid", "details": {},
                "message": "An image in this message is no longer available. Attach it again." })
    );
}
