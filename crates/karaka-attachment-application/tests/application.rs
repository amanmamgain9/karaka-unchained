//! Both calls against a stand-in application on localhost: what it
//! receives, checked as it would check it, and what each answer becomes.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, Attachments, ImageLimits, ImageMediaType, ImageRef,
};
use karaka_attachment_application::{
    ApplicationAttachments, AttachmentApplicationConfig, AttachmentApplicationPlugin, NO_GRANT,
};
use karaka_jws::SigningKey;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId, Runtime};
use karaka_model::{ModelRegistry, ModelsPlugin};
use karaka_server_auth::token::{Keys, Party, Purpose, Signer, Verifier};
use karaka_server_auth::{
    AuthFuture, ChatAuthority, ServiceCredentialsPlugin, ServiceTokens, ToolAuthority,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use AttachmentErrorKind::{Corrupt, NotFound, ReadFailed, Unavailable};

const GRANT: &str = "grant-secret";
const QUERY: &str = "query-secret";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";
/// More than any answer here needs, and less than a test should wait.
const TIMEOUT_MS: u64 = 5_000;

/// One request as the application gets it.
#[derive(Clone, Debug)]
struct Received {
    head: String,
    body: Value,
}

impl Received {
    fn token(&self) -> &str {
        self.head
            .lines()
            .find_map(|line| line.strip_prefix("authorization: Bearer "))
            .unwrap()
    }
}

async fn receive(socket: &mut TcpStream) -> Received {
    let mut bytes = Vec::new();
    loop {
        let read = socket.read_buf(&mut bytes).await.unwrap();
        assert!(read > 0, "the request broke off");
        let text = String::from_utf8_lossy(&bytes);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        if let Ok(body) = serde_json::from_str(body) {
            let head = head.to_owned();
            return Received { head, body };
        }
    }
}

/// An endpoint that answers each connection with the next of `answers`, as
/// written, and keeps the requests.
struct Application {
    url: String,
    received: Arc<Mutex<Vec<Received>>>,
    server: JoinHandle<()>,
}

impl Application {
    async fn new(answers: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/images?key={QUERY}",
            listener.local_addr().unwrap()
        );
        let received = Arc::<Mutex<Vec<Received>>>::default();
        let kept = Arc::clone(&received);
        let server = tokio::spawn(async move {
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = receive(&mut socket).await;
                kept.lock().unwrap().push(request);
                // The client may hang up on an answer it won't read.
                let _ = socket.write_all(&answer).await;
            }
        });
        Self {
            url,
            received,
            server,
        }
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

fn answer(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

fn json_answer(body: &Value) -> Vec<u8> {
    answer("200 OK", body.to_string().as_bytes())
}

/// A body whose length isn't said, ended by the connection's close.
fn unsized_answer(body: &[u8]) -> Vec<u8> {
    [b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n", body].concat()
}

struct Authority(Result<Option<ToolAuthority>, String>);

impl ChatAuthority for Authority {
    fn chat_authority<'a>(&'a self, session_id: &'a str) -> AuthFuture<'a, Option<ToolAuthority>> {
        assert_eq!(session_id, "chat-1");
        Box::pin(async { self.0.clone() })
    }
}

fn granted(application: &str) -> Authority {
    Authority(Ok(Some(ToolAuthority {
        application_id: application.into(),
        grant: GRANT.into(),
    })))
}

/// Karaka `local`'s tokens, and the application's side that checks them.
fn tokens() -> (Arc<ServiceTokens>, Verifier) {
    let key = SigningKey::from_pkcs8_der(&SigningKey::generate_pkcs8().unwrap()).unwrap();
    let verifier = Verifier::new(
        Party::Karaka("local".into()),
        Party::App("app".into()),
        Keys::new([("karaka-1", key.public_key_pem().as_str())]).unwrap(),
    );
    let signer = Signer::new("karaka-1", key);
    let tokens = ServiceTokens::new(Some("local"), Some(signer), Vec::new()).unwrap();
    (Arc::new(tokens), verifier)
}

fn config(url: &str, timeout_ms: u64, max_image_bytes: u64) -> AttachmentApplicationConfig {
    let row = json!({ "applicationId": "app", "url": url, "timeoutMs": timeout_ms,
                      "limits": { "maxImageBytes": max_image_bytes, "maxImageDimension": 99 } });
    AttachmentApplicationConfig::from_json(row.as_object().unwrap()).unwrap()
}

/// The photos at `url`, none over 64 bytes.
fn photos(url: &str) -> ApplicationAttachments {
    photos_within(url, TIMEOUT_MS)
}

fn photos_within(url: &str, timeout_ms: u64) -> ApplicationAttachments {
    let config = config(url, timeout_ms, 64);
    ApplicationAttachments::new(config, tokens().0, Arc::new(granted("app"))).unwrap()
}

fn photo(id: &str) -> ImageRef {
    ImageRef::new(id, ImageMediaType::Jpeg, 12, 4, 3)
}

fn photo_json(id: &str) -> Value {
    json!({ "attachmentId": id, "mediaType": "image/jpeg", "bytes": 12, "width": 4, "height": 3 })
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// `error`'s kind, once its words are known to hold no secret.
fn kind(error: &AttachmentError, url: &str) -> AttachmentErrorKind {
    for secret in [GRANT, QUERY, url, "Bearer", "127.0.0.1"] {
        for said in [error.to_string(), format!("{error:?}")] {
            assert!(!said.contains(secret), "{said}");
        }
    }
    error.kind
}

/// What each call makes of `answer`.
async fn both(raw: Vec<u8>) -> [AttachmentErrorKind; 2] {
    let application = Application::new(vec![raw.clone(), raw]).await;
    let url = &application.url;
    let photos = photos(url);
    let looked = photos.lookup("chat-1", &ids(&["a"])).await.unwrap_err();
    let read = photos.read("chat-1", &photo("a")).await.unwrap_err();
    [kind(&looked, url), kind(&read, url)]
}

#[tokio::test]
async fn each_call_is_a_signed_post_carrying_the_grant() {
    let named = json!({ "attachmentId": "b", "mediaType": "image/png", "bytes": 9, "width": 1,
                        "height": 2, "name": "wall.png", "url": "https://signed.example/x",
                        "originalDimensions": { "width": 10, "height": 20 } });
    let application = Application::new(vec![
        json_answer(&json!({ "images": [photo_json("a"), named], "more": true })),
        answer("200 OK", PNG),
    ])
    .await;
    let (tokens, verifier) = tokens();
    let config = config(&application.url, TIMEOUT_MS, 64);
    let photos = ApplicationAttachments::new(config, tokens, Arc::new(granted("app"))).unwrap();
    assert_eq!(photos.limits().max_image_bytes, 64);
    assert_eq!(photos.limits().max_images_per_chat, 20);

    // Only the contract's fields reach the log.
    let second = ImageRef {
        name: Some("wall.png".into()),
        ..ImageRef::new("b", ImageMediaType::Png, 9, 1, 2)
    };
    assert_eq!(
        photos.lookup("chat-1", &ids(&["a", "b"])).await,
        Ok(vec![photo("a"), second])
    );
    let read = photos.read("chat-1", &photo("a")).await.unwrap();
    assert_eq!(read.data, PNG);

    let [lookup, read] = &application.received()[..] else {
        panic!("two requests");
    };
    assert_eq!(
        lookup.body,
        json!({ "method": "imageLookup", "body": {
            "chatId": "chat-1", "ids": ["a", "b"],
            "limits": { "maxBytes": 64, "maxDimension": 99 } } })
    );
    assert_eq!(
        read.body,
        json!({ "method": "imageRead", "body": { "chatId": "chat-1", "id": "a" } })
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut seen = Vec::new();
    for request in [lookup, read] {
        assert!(
            request
                .head
                .starts_with(&format!("POST /images?key={QUERY} ")),
            "{}",
            request.head
        );
        assert!(request.head.contains("content-type: application/json"));
        let verified = verifier.verify(request.token(), Purpose::Tools, now);
        let verified = verified.expect("a tools token for the application");
        assert_eq!(verified.grant.as_deref(), Some(GRANT));
        seen.push(verified.jti);
    }
    assert_ne!(seen[0], seen[1], "a fresh token each time");
}

#[tokio::test]
async fn each_status_says_whether_the_photo_is_gone_or_to_try_again() {
    for (status, expected) in [
        ("404 Not Found", NotFound),
        ("410 Gone", NotFound),
        ("408 Request Timeout", Unavailable),
        ("425 Too Early", Unavailable),
        ("429 Too Many Requests", Unavailable),
        ("500 Internal Server Error", Unavailable),
        ("503 Service Unavailable", Unavailable),
        ("599 X", Unavailable),
        ("400 Bad Request", ReadFailed),
        ("401 Unauthorized", ReadFailed),
        ("403 Forbidden", ReadFailed),
        ("413 Content Too Large", ReadFailed),
        ("201 Created", ReadFailed),
        ("204 No Content", ReadFailed),
    ] {
        // What the application says of it isn't repeated.
        let body: &[u8] = if status.starts_with("204") {
            b""
        } else {
            QUERY.as_bytes()
        };
        assert_eq!(both(answer(status, body)).await, [expected; 2], "{status}");
    }
}

#[tokio::test]
async fn a_redirect_is_refused_and_not_followed() {
    let elsewhere = Application::new(vec![answer("200 OK", PNG)]).await;
    for status in ["301 X", "302 X", "307 X", "308 X"] {
        let redirect = format!(
            "HTTP/1.1 {status}\r\nlocation: {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            elsewhere.url
        );
        assert_eq!(both(redirect.into_bytes()).await, [ReadFailed; 2]);
    }
    assert!(elsewhere.received().is_empty());
}

#[tokio::test]
async fn an_application_that_cant_be_reached_is_worth_trying_again() {
    // Nobody listens.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = format!("http://{}/i?key={QUERY}", listener.local_addr().unwrap());
    drop(listener);
    let error = photos(&closed).lookup("chat-1", &ids(&["a"])).await;
    assert_eq!(kind(&error.unwrap_err(), &closed), Unavailable);

    // The connection breaks off before an answer, and within one.
    assert_eq!(both(Vec::new()).await, [Unavailable; 2]);
    let mut cut = answer("200 OK", PNG);
    cut.truncate(cut.len() - 1);
    assert_eq!(both(cut).await, [Unavailable; 2]);

    // It accepts, and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/i?key={QUERY}", silent.local_addr().unwrap());
    let error = photos_within(&url, 100).read("chat-1", &photo("a")).await;
    assert_eq!(kind(&error.unwrap_err(), &url), Unavailable);
}

#[tokio::test]
async fn a_photo_too_large_is_given_up_as_soon_as_it_is_known() {
    let whole = [PNG, &[0; 52]].concat();
    assert_eq!(whole.len(), 64);
    let over = [PNG, &[0; 53]].concat();
    let application = Application::new(vec![
        answer("200 OK", &whole),
        unsized_answer(&whole),
        answer("200 OK", &over),
        unsized_answer(&over),
    ])
    .await;
    let photos = photos(&application.url);
    for _ in 0..2 {
        let read = photos.read("chat-1", &photo("a")).await.unwrap();
        assert_eq!(read.data, whole);
    }
    for _ in 0..2 {
        let error = photos.read("chat-1", &photo("a")).await.unwrap_err();
        assert_eq!(kind(&error, &application.url), Corrupt);
    }
    application.server.await.unwrap();

    // Neither the rest of a body that says it is too long, nor the end of
    // one that never says, is waited for.
    for head in [
        "HTTP/1.1 200 OK\r\ncontent-length: 65\r\n\r\n",
        "HTTP/1.1 200 OK\r\n\r\n",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/i", listener.local_addr().unwrap());
        let endless = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            receive(&mut socket).await;
            socket.write_all(head.as_bytes()).await.unwrap();
            if !head.contains("content-length") {
                while socket.write_all(&[0; 1024]).await.is_ok() {}
            }
            // Held open until the client has hung up.
            let _ = socket.read(&mut [0; 1]).await;
        });
        let started = Instant::now();
        let error = photos_within(&url, TIMEOUT_MS)
            .read("chat-1", &photo("a"))
            .await;
        assert_eq!(error.unwrap_err().kind, Corrupt, "{head}");
        assert!(started.elapsed() < Duration::from_millis(TIMEOUT_MS / 2));
        tokio::time::timeout(Duration::from_secs(5), endless)
            .await
            .expect("the client hung up")
            .unwrap();
    }
}

#[tokio::test]
async fn a_lookup_answered_wrongly_is_refused() {
    let images = |images: Value| json_answer(&json!({ "images": images }));
    let a = || photo_json("a");
    let b = || photo_json("b");
    let with = |key: &str, value: Value| {
        let mut image = b();
        image[key] = value;
        images(json!([a(), image]))
    };
    let answers = vec![
        // The order, and the count.
        images(json!([b(), a()])),
        images(json!([a()])),
        images(json!([])),
        images(json!([a(), b(), b()])),
        images(json!([a(), a()])),
        // The shape.
        with("mediaType", json!("image/bmp")),
        with("bytes", json!(-1)),
        with("width", json!("4")),
        with("name", json!(null)),
        json_answer(&json!([a(), b()])),
        json_answer(&json!({ "image": [] })),
        answer("200 OK", b"<html>"),
        answer("200 OK", b""),
        // The size, both ways.
        answer("200 OK", &vec![b' '; 256 * 1024 + 1]),
        unsized_answer(&vec![b' '; 256 * 1024 + 1]),
    ];
    let count = answers.len();
    let application = Application::new(answers).await;
    let photos = photos(&application.url);
    for index in 0..count {
        let looked = photos.lookup("chat-1", &ids(&["a", "b"])).await;
        let error = looked.expect_err(&format!("answer {index}"));
        assert_eq!(kind(&error, &application.url), ReadFailed, "{index}");
    }
}

/// Whatever the reference says: this one says JPEG.
#[tokio::test]
async fn a_photos_type_is_its_bytes_own() {
    let mut answers = Vec::new();
    let kinds = [
        (PNG, Some(ImageMediaType::Png)),
        (b"\xff\xd8\xff\xe0 jpeg", Some(ImageMediaType::Jpeg)),
        (b"RIFF\x04\0\0\0WEBPVP8 ", Some(ImageMediaType::Webp)),
        (b"GIF89a gif", Some(ImageMediaType::Gif)),
        (b"BM a bitmap", None),
        (b"{\"error\":\"no\"}", None),
        (b"", None),
    ];
    for (data, _) in kinds {
        answers.push(answer("200 OK", data));
    }
    let application = Application::new(answers).await;
    let photos = photos(&application.url);
    for (data, expected) in kinds {
        let read = photos.read("chat-1", &photo("a")).await;
        match expected {
            Some(kind) => {
                let read = read.unwrap();
                assert_eq!((read.media_type, &read.data[..]), (kind, data));
            }
            None => assert_eq!(kind(&read.unwrap_err(), &application.url), Corrupt),
        }
    }
}

#[tokio::test]
async fn a_photo_that_cant_be_read_is_logged_unless_it_is_gone() {
    let application = Application::new(vec![
        answer("403 Forbidden", b""),
        answer("404 Not Found", b""),
        answer("200 OK", PNG),
    ])
    .await;
    let lines = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&lines);
    let photos = photos(&application.url).on_log(Arc::new(move |line: &str| {
        log.lock().unwrap().push(line.to_owned());
    }));
    for _ in 0..3 {
        let _ = photos.read("chat-1", &photo("a")).await;
    }
    assert_eq!(
        *lines.lock().unwrap(),
        ["couldn't read image \"a\": the application refused an image request (403)"]
    );
}

#[tokio::test]
async fn nothing_is_sent_without_the_chats_grant() {
    let application = Application::new(vec![answer("200 OK", PNG)]).await;
    let unsigned = || Arc::new(ServiceTokens::new(None, None, Vec::new()).unwrap());
    for (services, authority, expected, message) in [
        (tokens().0, Authority(Ok(None)), ReadFailed, NO_GRANT),
        (
            tokens().0,
            granted("other"),
            ReadFailed,
            "the chat is another application's",
        ),
        (
            tokens().0,
            Authority(Err("storage is down".into())),
            Unavailable,
            "couldn't tell whose chat it is: storage is down",
        ),
        (
            unsigned(),
            granted("app"),
            ReadFailed,
            "server-auth: no signing key is configured to sign tools tokens with",
        ),
    ] {
        let config = config(&application.url, TIMEOUT_MS, 64);
        let photos = ApplicationAttachments::new(config, services, Arc::new(authority)).unwrap();
        let looked = photos.lookup("chat-1", &ids(&["a"])).await.unwrap_err();
        let read = photos.read("chat-1", &photo("a")).await.unwrap_err();
        for error in [looked, read] {
            assert_eq!(kind(&error, &application.url), expected);
            assert_eq!(error.message, message);
        }
    }
    assert!(application.received().is_empty());
}

struct AuthorityPlugin;

impl Plugin for AuthorityPlugin {
    fn name(&self) -> &str {
        "authority"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn ChatAuthority>()]
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        ctx.provide::<dyn ChatAuthority>(Arc::new(granted("app")));
        Ok(())
    }
}

#[tokio::test]
async fn the_plugin_gives_the_models_the_applications_photos() {
    let application = Application::new(vec![answer("200 OK", PNG)]).await;
    let plugin = AttachmentApplicationPlugin::new(config(&application.url, TIMEOUT_MS, 64));
    assert!(!format!("{plugin:?}").contains(QUERY));
    let runtime = Runtime::start(vec![
        Box::new(plugin),
        Box::new(AuthorityPlugin),
        Box::new(ServiceCredentialsPlugin::with(tokens().0)),
        Box::new(ModelsPlugin),
    ])
    .await
    .unwrap();
    let photos = runtime.get::<ModelRegistry>().attachments().unwrap();
    assert_eq!(
        photos.limits(),
        ImageLimits {
            max_image_bytes: 64,
            max_image_dimension: 99,
            ..ImageLimits::default()
        }
    );
    let read = photos.read("chat-1", &photo("a")).await.unwrap();
    assert_eq!(read.media_type, ImageMediaType::Png);
}
