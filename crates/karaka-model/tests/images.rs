//! What a registry's models do with a request's photos before the provider
//! sees it.

use std::collections::HashMap;
use std::future::poll_fn;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, AttachmentFuture, Attachments, ImageBytes, ImageLimits,
    ImageMediaType, ImageRef, InMemoryAttachments, SaveImage,
};
use karaka_model::{
    Backoff, Block, ErrorKind, Event, EventStream, FinishReason, IMAGE_UNAVAILABLE,
    IMAGE_UNREADABLE, Image, Message, Model, ModelError, ModelInfo, ModelInfoError, ModelRegistry,
    RegistryError, Request, RetryPolicy, Role, UNKNOWN_MODEL, Usage, complete, stream_of,
};
use tokio::sync::Semaphore;

const CHAT: &str = "chat-1";
const TEXT_ONLY: &str = "[image omitted because this model accepts text only]";

/// Records what it is sent and answers "ok". `sees` reads images, `blind`
/// doesn't, and it serves no other model.
#[derive(Default)]
struct Recorder(Mutex<Vec<Request>>);

impl Recorder {
    fn only_request(&self) -> Request {
        let requests = self.0.lock().unwrap();
        let [request] = &requests[..] else {
            panic!("one request reached the provider, not {}", requests.len());
        };
        request.clone()
    }

    fn calls(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl Model for Recorder {
    fn provider(&self) -> &str {
        "recorder"
    }

    fn stream(&self, request: Request) -> EventStream {
        self.0.lock().unwrap().push(request);
        let answer = [Block::Text("ok".into())];
        let events = stream_of(&answer, FinishReason::Stop, Usage::default());
        Box::pin(futures_util::stream::iter(events.into_iter().map(Ok)))
    }

    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::Always {
            backoff: Backoff::default(),
        }
    }

    fn model_info(&self, model: &str) -> Result<ModelInfo, ModelInfoError> {
        match model {
            "sees" | "blind" => Ok(ModelInfo {
                context_window: Some(1000),
                default_max_tokens: Some(10),
                reads_images: model == "sees",
            }),
            _ => Err(ModelInfoError::new("no such model", UNKNOWN_MODEL)),
        }
    }
}

/// Photos that wait for a permit each, or fail as told.
struct Gated {
    gate: Semaphore,
    failures: HashMap<String, AttachmentErrorKind>,
    /// The session and photo of every read, in the order they started.
    started: Mutex<Vec<(String, String)>>,
    reading: AtomicUsize,
    most_at_once: AtomicUsize,
}

impl Gated {
    fn new(permits: usize) -> Self {
        Self {
            gate: Semaphore::new(permits),
            failures: HashMap::new(),
            started: Mutex::default(),
            reading: AtomicUsize::new(0),
            most_at_once: AtomicUsize::new(0),
        }
    }

    fn failing(id: &str, kind: AttachmentErrorKind) -> Self {
        Self {
            failures: [(id.to_owned(), kind)].into(),
            ..Self::new(100)
        }
    }

    fn started(&self) -> Vec<String> {
        let started = self.started.lock().unwrap();
        started.iter().map(|(_, id)| id.clone()).collect()
    }
}

/// Counts a read as over when it ends or is dropped.
struct Reading<'a>(&'a AtomicUsize);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Attachments for Gated {
    fn limits(&self) -> ImageLimits {
        ImageLimits::default()
    }

    fn check<'a>(&'a self, _: &'a SaveImage) -> AttachmentFuture<'a, ImageRef> {
        unreachable!("a model call only reads photos")
    }

    fn save<'a>(&'a self, _: &'a str, _: SaveImage) -> AttachmentFuture<'a, ImageRef> {
        unreachable!("a model call only reads photos")
    }

    fn read<'a>(
        &'a self,
        session_id: &'a str,
        image: &'a ImageRef,
    ) -> AttachmentFuture<'a, ImageBytes> {
        Box::pin(async move {
            let id = image.attachment_id.clone();
            self.started
                .lock()
                .unwrap()
                .push((session_id.to_owned(), id.clone()));
            let now = self.reading.fetch_add(1, Ordering::SeqCst) + 1;
            let _reading = Reading(&self.reading);
            self.most_at_once.fetch_max(now, Ordering::SeqCst);
            self.gate.acquire().await.unwrap().forget();
            match self.failures.get(&id) {
                Some(kind) => Err(AttachmentError::new(*kind, "the store is down")),
                None => Ok(bytes(&id)),
            }
        })
    }
}

fn photo(id: &str) -> ImageRef {
    ImageRef::new(id, ImageMediaType::Png, 3, 2, 1)
}

/// A photo's bytes are its id, so a test can tell whose they are.
fn bytes(id: &str) -> ImageBytes {
    ImageBytes {
        media_type: ImageMediaType::Png,
        data: id.as_bytes().to_vec(),
    }
}

fn image(id: &str) -> Block {
    Block::image(photo(id))
}

/// The same block once its bytes are read.
fn read_image(id: &str) -> Block {
    Block::Image(Box::new(Image {
        reference: photo(id),
        bytes: Some(Arc::new(bytes(id))),
    }))
}

fn text(text: &str) -> Block {
    Block::Text(text.into())
}

fn user(content: Vec<Block>) -> Message {
    Message {
        role: Role::User,
        content,
    }
}

fn request(model: &str, content: Vec<Block>) -> Request {
    let mut request = Request::new(model, vec![user(content)]);
    request.session_id = Some(CHAT.into());
    request
}

/// A registry with one route, `r`, that reads from `attachments`.
fn registry(attachments: Option<Arc<dyn Attachments>>) -> (ModelRegistry, Arc<Recorder>) {
    let registry = ModelRegistry::new();
    let recorder = Arc::new(Recorder::default());
    registry
        .register("r", Arc::clone(&recorder) as Arc<dyn Model>)
        .unwrap();
    // After registering: the order plugins start in must not matter.
    if let Some(attachments) = attachments {
        registry.set_attachments(attachments).unwrap();
    }
    (registry, recorder)
}

/// Sends `content` to `model` and gives back what the provider was sent.
async fn sent(
    attachments: Option<Arc<dyn Attachments>>,
    model: &str,
    content: Vec<Block>,
) -> Vec<Block> {
    let (registry, recorder) = registry(attachments);
    let answer = complete(
        registry.get("r").unwrap().as_ref(),
        request(model, content.clone()),
    )
    .await
    .expect("the call works");
    assert_eq!(answer.message.text(), "ok");
    recorder.only_request().messages.remove(0).content
}

async fn failure(attachments: Gated, content: Vec<Block>) -> ModelError {
    let (registry, recorder) = registry(Some(Arc::new(attachments)));
    let error = complete(
        registry.get("r").unwrap().as_ref(),
        request("sees", content),
    )
    .await
    .expect_err("the call fails");
    assert_eq!(recorder.calls(), 0, "nothing reaches the provider");
    error
}

/// Polls `stream` once.
fn poll(stream: &mut EventStream) -> Poll<Option<Result<Event, ModelError>>> {
    stream
        .as_mut()
        .poll_next(&mut Context::from_waker(Waker::noop()))
}

#[tokio::test]
async fn a_request_without_images_reaches_the_provider_untouched_and_at_once() {
    let store = Arc::new(Gated::new(0));
    let (registry, recorder) = registry(Some(store.clone()));
    let mut request = request("sees", vec![text("hi"), text("")]);
    request.messages.push(Message::system("be brief"));
    request.max_tokens = Some(7);
    // With no session either: only photos need one.
    request.session_id = None;

    let _stream = registry.get("r").unwrap().stream(request.clone());
    // The provider's own stream, not one that starts it when polled.
    assert_eq!(recorder.only_request(), request);
    assert!(store.started().is_empty());
}

#[tokio::test]
async fn images_are_read_for_the_chat_and_stay_where_they_were() {
    let store = Arc::new(Gated::new(100));
    let (registry, recorder) = registry(Some(store.clone()));
    let mut request = request("sees", vec![image("a"), text("and"), image("b")]);
    request.messages.push(Message {
        role: Role::Assistant,
        content: vec![text("two walls")],
    });
    request.messages.push(user(vec![text("this?"), image("c")]));
    let mut expected = request.clone();
    expected.messages[0].content = vec![read_image("a"), text("and"), read_image("b")];
    expected.messages[2].content = vec![text("this?"), read_image("c")];

    complete(registry.get("r").unwrap().as_ref(), request)
        .await
        .unwrap();
    // Everything else in the request is as it was.
    assert_eq!(recorder.only_request(), expected);
    let started = store.started.lock().unwrap();
    assert_eq!(
        *started,
        ["a", "b", "c"].map(|id| (CHAT.to_owned(), id.to_owned()))
    );
}

#[tokio::test]
async fn a_photo_twice_in_a_request_is_read_once() {
    let store = Arc::new(Gated::new(100));
    let content = sent(
        Some(store.clone()),
        "sees",
        vec![image("a"), image("b"), image("a")],
    )
    .await;
    assert_eq!(content, [read_image("a"), read_image("b"), read_image("a")]);
    assert_eq!(store.started(), ["a", "b"]);
    // And held in memory once.
    let shared = |block: &Block| match block {
        Block::Image(image) => image.bytes.clone().unwrap(),
        other => panic!("not an image: {other:?}"),
    };
    assert!(Arc::ptr_eq(&shared(&content[0]), &shared(&content[2])));
}

#[tokio::test]
async fn at_most_four_are_read_at_once_and_order_is_kept() {
    let store = Arc::new(Gated::new(0));
    let (registry, recorder) = registry(Some(store.clone()));
    let ids: Vec<String> = (0..10).map(|n| n.to_string()).collect();
    let content = ids.iter().map(|id| image(id)).collect();
    let mut stream = registry.get("r").unwrap().stream(request("sees", content));

    assert!(poll(&mut stream).is_pending());
    assert_eq!(store.started(), ids[..4]);
    // One finishing lets one more start.
    store.gate.add_permits(1);
    assert!(poll(&mut stream).is_pending());
    assert_eq!(store.started(), ids[..5]);

    store.gate.add_permits(9);
    while poll_fn(|cx| stream.as_mut().poll_next(cx)).await.is_some() {}
    assert_eq!(store.started(), ids);
    assert_eq!(store.most_at_once.load(Ordering::SeqCst), 4);
    let expected: Vec<Block> = ids.iter().map(|id| read_image(id)).collect();
    assert_eq!(recorder.only_request().messages[0].content, expected);
}

#[tokio::test]
async fn nothing_is_read_before_the_first_poll() {
    let store = Arc::new(Gated::new(100));
    let (registry, recorder) = registry(Some(store.clone()));
    let mut stream = registry
        .get("r")
        .unwrap()
        .stream(request("sees", vec![image("a")]));
    tokio::task::yield_now().await;
    assert!(store.started().is_empty());
    assert_eq!(recorder.calls(), 0);

    assert!(matches!(poll(&mut stream), Poll::Ready(Some(Ok(_)))));
    assert_eq!(store.started(), ["a"]);
}

#[tokio::test]
async fn dropping_the_stream_drops_the_reads() {
    let store = Arc::new(Gated::new(0));
    let (registry, recorder) = registry(Some(store.clone()));
    let mut stream = registry
        .get("r")
        .unwrap()
        .stream(request("sees", vec![image("a"), image("b")]));
    assert!(poll(&mut stream).is_pending());
    assert_eq!(store.reading.load(Ordering::SeqCst), 2);
    drop(stream);
    assert_eq!(store.reading.load(Ordering::SeqCst), 0);
    assert_eq!(recorder.calls(), 0);
}

#[tokio::test]
async fn a_model_that_reads_only_text_is_told_and_nothing_is_read() {
    // `other` is a model its route doesn't know: unknown means text only.
    for model in ["blind", "other"] {
        let store = Arc::new(Gated::new(0));
        let content = sent(
            Some(store.clone()),
            model,
            vec![text("look"), image("a"), image("b")],
        )
        .await;
        assert_eq!(content, [text("look"), text(TEXT_ONLY), text(TEXT_ONLY)]);
        assert!(store.started().is_empty());
    }
    // Which it is told even when no photo could be read.
    assert_eq!(
        sent(None, "blind", vec![image("a")]).await,
        [text(TEXT_ONLY)]
    );
}

#[tokio::test]
async fn a_photo_that_is_gone_becomes_a_note_beside_the_ones_that_arent() {
    let store = InMemoryAttachments::new();
    store.insert(CHAT, photo("a"), b"a".to_vec());
    // Another chat's photo is as gone as a deleted one.
    store.insert("chat-2", photo("b"), b"b".to_vec());
    let content = sent(
        Some(Arc::new(store)),
        "sees",
        vec![image("gone"), image("a"), image("b")],
    )
    .await;
    assert_eq!(
        content,
        [
            text(IMAGE_UNAVAILABLE),
            read_image("a"),
            text(IMAGE_UNAVAILABLE)
        ]
    );
}

#[tokio::test]
async fn with_nothing_to_read_from_every_photo_is_gone() {
    let content = sent(None, "sees", vec![text("look"), image("a")]).await;
    assert_eq!(content, [text("look"), text(IMAGE_UNAVAILABLE)]);
}

#[tokio::test]
async fn a_temporary_failure_ends_the_call_and_can_be_retried() {
    let error = failure(
        Gated::failing("b", AttachmentErrorKind::Unavailable),
        vec![image("a"), image("b")],
    )
    .await;
    assert_eq!(error.kind, ErrorKind::Network);
    assert!(error.kind.is_retryable());
    assert_eq!(
        error.message,
        "couldn't read image \"b\": the store is down"
    );
}

// The chat carries every photo it ever had, so one that can't be read must
// not end each turn from then on.
#[tokio::test]
async fn a_photo_that_cant_be_read_becomes_a_note_and_the_call_goes_on() {
    for kind in [
        AttachmentErrorKind::ReadFailed,
        AttachmentErrorKind::Corrupt,
        AttachmentErrorKind::InvalidRef,
    ] {
        let store = Gated::failing("b", kind);
        let content = sent(
            Some(Arc::new(store)),
            "sees",
            vec![image("a"), image("b"), text("which?")],
        )
        .await;
        assert_eq!(
            content,
            [read_image("a"), text(IMAGE_UNREADABLE), text("which?")],
            "{kind:?}"
        );
    }
}

#[tokio::test]
async fn a_request_that_names_no_session_cant_read_photos() {
    let store = Arc::new(Gated::new(100));
    let (registry, recorder) = registry(Some(store.clone()));
    let request = Request::new("sees", vec![user(vec![image("a")])]);
    let error = complete(registry.get("r").unwrap().as_ref(), request)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidRequest);
    assert!(store.started().is_empty());
    assert_eq!(recorder.calls(), 0);
}

/// Every method of the trait but `stream`.
#[test]
fn everything_else_is_the_providers_own() {
    let (registry, recorder) = registry(None);
    let model = registry.get("r").unwrap();
    assert_eq!(model.provider(), "recorder");
    assert_eq!(model.retry_policy(), recorder.retry_policy());
    assert_ne!(model.retry_policy(), RetryPolicy::default());
    for id in ["sees", "blind", "other"] {
        assert_eq!(model.model_info(id), recorder.model_info(id));
        assert_eq!(
            registry.resolve_model_info("r", id),
            recorder.model_info(id)
        );
    }
}

#[test]
fn attachments_are_set_once_and_given_back() {
    let registry = ModelRegistry::new();
    assert!(registry.attachments().is_none());
    let first: Arc<dyn Attachments> = Arc::new(InMemoryAttachments::new());
    registry.set_attachments(Arc::clone(&first)).unwrap();
    let error = registry
        .set_attachments(Arc::new(InMemoryAttachments::new()))
        .unwrap_err();
    assert_eq!(error, RegistryError::AttachmentsAlreadySet);
    assert!(Arc::ptr_eq(&registry.attachments().unwrap(), &first));
}

/// Compiles only if a call that reads photos can move between threads.
#[test]
fn a_call_with_images_works_across_threads() {
    fn assert_send<T: Send>(_: T) {}

    let (registry, _) = registry(Some(Arc::new(Gated::new(100))));
    let model = registry.get("r").unwrap();
    assert_send(complete(model.as_ref(), request("sees", vec![image("a")])));
}
