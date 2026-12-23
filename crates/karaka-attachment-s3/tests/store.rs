//! Both requests against a stand-in store on localhost: what it receives,
//! with the signature checked as S3 would check it, and what each answer
//! becomes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use karaka_attachment::{AttachmentBackup, AttachmentError, AttachmentErrorKind, ImageMediaType};
use karaka_attachment_s3::{AttachmentS3Config, AttachmentS3Plugin, S3Backup};
use karaka_credentials::{
    CredentialFuture, CredentialRef, Credentials, CredentialsPlugin, ResolvedCredential,
};
use karaka_kernel::{Plugin, Runtime};
use ring::{digest, hmac};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use AttachmentErrorKind::{Corrupt, InvalidRef, NotFound, ReadFailed, Unavailable};

const KEY_ID: &str = "KEYIDONE1";
const SECRET: &str = "secret/one+1";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\xff\r\n\r\nrest";
const KEY: &str = "Y2hhdA==/0af9";
const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// More than any answer here needs, and less than a test should wait.
const TIMEOUT_MS: u64 = 5_000;

/// Credentials a test can change.
#[derive(Clone, Default)]
struct Keys(Arc<Mutex<HashMap<String, Result<String, String>>>>);

impl Keys {
    fn new(id: &str, secret: &str) -> Self {
        let keys = Self::default();
        keys.set("S3_KEY_ID", Ok(id.into()));
        keys.set("S3_SECRET", Ok(secret.into()));
        keys
    }

    fn set(&self, name: &str, value: Result<String, String>) {
        self.0.lock().unwrap().insert(name.into(), value);
    }
}

impl Credentials for Keys {
    fn resolve<'a>(&'a self, reference: &'a CredentialRef) -> CredentialFuture<'a> {
        let value = self.0.lock().unwrap().get(reference.as_str()).cloned();
        Box::pin(async move {
            Ok(value.transpose()?.map(|value| ResolvedCredential {
                value,
                source: "test".into(),
            }))
        })
    }
}

/// One request as the store gets it.
#[derive(Clone, Debug)]
struct Received {
    /// Such as `GET /bucket/key HTTP/1.1`.
    line: String,
    /// Lower-case names, in alphabetical order.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> &str {
        let found = self.headers.iter().find(|(key, _)| key == name);
        found.map_or("", |(_, value)| value)
    }

    fn path(&self) -> &str {
        self.line.split(' ').nth(1).unwrap()
    }

    /// Signs the request again from what arrived, as S3 does.
    fn assert_signed_by(&self, id: &str, secret: &str) {
        let authorization = self.header("authorization");
        let signed = authorization
            .split_once("SignedHeaders=")
            .and_then(|(_, rest)| rest.split_once(','))
            .unwrap()
            .0;
        let mut canonical = format!(
            "{}\n{}\n\n",
            self.line.split(' ').next().unwrap(),
            self.path()
        );
        for name in signed.split(';') {
            canonical += &format!("{name}:{}\n", self.header(name));
        }
        canonical += &format!("\n{signed}\n{}", sha256(&self.body));
        let time = self.header("x-amz-date");
        let scope = format!("{}/eu-west-1/s3/aws4_request", &time[..8]);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
            sha256(canonical.as_bytes())
        );
        let mut key = format!("AWS4{secret}").into_bytes();
        for part in scope.split('/') {
            key = mac(&key, part);
        }
        let signature = hex(&mac(&key, &to_sign));
        assert_eq!(
            authorization,
            format!(
                "AWS4-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders={signed}, \
                 Signature={signature}"
            )
        );
    }
}

fn sha256(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn mac(key: &[u8], data: &str) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&key, data.as_bytes()).as_ref().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn receive(socket: &mut TcpStream) -> Received {
    let mut bytes = Vec::new();
    loop {
        let read = socket.read_buf(&mut bytes).await.unwrap();
        assert!(read > 0, "the request broke off");
        let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let (line, headers) = head.split_once("\r\n").unwrap();
        let mut headers: Vec<(String, String)> = headers
            .lines()
            .map(|header| header.split_once(": ").unwrap())
            .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
            .collect();
        headers.sort();
        let mut request = Received {
            line: line.to_owned(),
            headers,
            body: bytes[end + 4..].to_vec(),
        };
        let length = request.header("content-length").parse().unwrap_or(0);
        while request.body.len() < length {
            socket.read_buf(&mut request.body).await.unwrap();
        }
        return request;
    }
}

/// A store that answers each connection with the next of `answers`, as
/// written, and keeps the requests. After the last it holds on, silent.
struct Store {
    address: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Store {
    async fn new(answers: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::<Mutex<Vec<Received>>>::default();
        let kept = Arc::clone(&received);
        tokio::spawn(async move {
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = receive(&mut socket).await;
                kept.lock().unwrap().push(request);
                // The client may hang up on an answer it won't read.
                let _ = socket.write_all(&answer).await;
            }
            let mut held = Vec::new();
            loop {
                held.push(listener.accept().await.unwrap());
            }
        });
        Self { address, received }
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

/// A body whose length isn't said, ended by the connection's close.
fn unsized_answer(body: &[u8]) -> Vec<u8> {
    [b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n", body].concat()
}

/// An S3 error, with the details a real one quotes back.
fn s3_error(status: &str, code: &str) -> Vec<u8> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code>\
         <Message>detail-secret</Message><AWSAccessKeyId>{KEY_ID}</AWSAccessKeyId>\
         <SignatureProvided>detail-secret</SignatureProvided></Error>"
    );
    answer(status, body.as_bytes())
}

fn config(endpoint: &str, prefix: &str, timeout_ms: u64) -> AttachmentS3Config {
    let row = json!({
        "endpoint": endpoint, "region": "eu-west-1", "bucket": "chat-photos", "prefix": prefix,
        "accessKeyIdCredential": "S3_KEY_ID", "secretAccessKeyCredential": "S3_SECRET",
        "timeoutMs": timeout_ms,
    });
    AttachmentS3Config::from_json(row.as_object().unwrap()).unwrap()
}

fn backup(address: &str) -> S3Backup {
    let endpoint = format!("{address}/storage/v1/s3");
    let keys = Arc::new(Keys::new(KEY_ID, SECRET));
    S3Backup::new(config(&endpoint, "photos", TIMEOUT_MS), keys).unwrap()
}

/// What a `GET` answered with `answer` becomes.
async fn get(answer: Vec<u8>, max_bytes: u64) -> Result<Vec<u8>, AttachmentError> {
    let store = Store::new(vec![answer]).await;
    let got = backup(&store.address).get(KEY, max_bytes).await;
    assert_eq!(store.received().len(), 1);
    got
}

/// What a `PUT` answered with `answer` becomes.
async fn put(answer: Vec<u8>) -> Result<(), AttachmentError> {
    let store = Store::new(vec![answer]).await;
    let put = backup(&store.address)
        .put(KEY, ImageMediaType::Png, PNG)
        .await;
    assert_eq!(store.received().len(), 1);
    put
}

fn assert_no_secrets(text: &str) {
    for secret in [
        KEY_ID,
        SECRET,
        "detail-secret",
        "AWS4",
        "Signature=",
        "127.0.0.1",
        "http",
        KEY,
    ] {
        assert!(!text.contains(secret), "{secret:?} is in {text:?}");
    }
}

#[tokio::test]
async fn a_put_and_a_get_send_exactly_these_requests() {
    let store = Store::new(vec![answer("200 OK", b""), answer("200 OK", PNG)]).await;
    let backup = backup(&store.address)
        .with_clock(Arc::new(|| UNIX_EPOCH + Duration::from_secs(1_369_353_600)));
    backup.put(KEY, ImageMediaType::Png, PNG).await.unwrap();
    assert_eq!(backup.get(KEY, PNG.len() as u64).await.unwrap(), PNG);

    let host = store.address.strip_prefix("http://").unwrap();
    let credential =
        format!("AWS4-HMAC-SHA256 Credential={KEY_ID}/20130524/eu-west-1/s3/aws4_request");
    let received = store.received();
    let [put, get] = received.as_slice() else {
        panic!("{received:?}")
    };
    let expect = |request: &Received, headers: &[(&str, &str)], signed: &str| {
        let authorization = request.header("authorization");
        assert!(
            authorization.starts_with(&format!("{credential}, SignedHeaders={signed}, Signature=")),
            "{authorization}"
        );
        let sent: Vec<(&str, &str)> = request
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .filter(|(name, _)| *name != "authorization")
            .collect();
        assert_eq!(sent, headers);
        request.assert_signed_by(KEY_ID, SECRET);
    };

    let path = "/storage/v1/s3/chat-photos/photos/Y2hhdA%3D%3D/0af9";
    assert_eq!(put.line, format!("PUT {path} HTTP/1.1"));
    assert_eq!(put.body, PNG);
    expect(
        put,
        &[
            ("accept", "*/*"),
            ("content-length", &PNG.len().to_string()),
            ("content-type", "image/png"),
            ("host", host),
            ("x-amz-content-sha256", &sha256(PNG)),
            ("x-amz-date", "20130524T000000Z"),
        ],
        "content-type;host;x-amz-content-sha256;x-amz-date",
    );
    assert_eq!(get.line, format!("GET {path} HTTP/1.1"));
    assert!(get.body.is_empty());
    expect(
        get,
        &[
            ("accept", "*/*"),
            ("host", host),
            ("x-amz-content-sha256", EMPTY_HASH),
            ("x-amz-date", "20130524T000000Z"),
        ],
        "host;x-amz-content-sha256;x-amz-date",
    );
}

#[tokio::test]
async fn an_object_is_at_the_endpoints_path_the_bucket_and_the_prefix() {
    for (path, prefix, expected) in [
        ("", "", "/chat-photos/a/b"),
        ("/", "photos", "/chat-photos/photos/a/b"),
        (
            "/s3/",
            "my app/photos",
            "/s3/chat-photos/my%20app/photos/a/b",
        ),
    ] {
        let store = Store::new(vec![answer("200 OK", b"")]).await;
        let endpoint = format!("{}{path}", store.address);
        let keys = Arc::new(Keys::new(KEY_ID, SECRET));
        let backup = S3Backup::new(config(&endpoint, prefix, TIMEOUT_MS), keys).unwrap();
        backup.put("a/b", ImageMediaType::Jpeg, PNG).await.unwrap();
        let received = store.received();
        assert_eq!(received[0].path(), expected);
        received[0].assert_signed_by(KEY_ID, SECRET);
    }
}

#[tokio::test]
async fn a_key_that_isnt_a_path_is_refused_before_any_request() {
    let store = Store::new(Vec::new()).await;
    let backup = backup(&store.address);
    for key in ["", "/a", "a/", "a//b", "./a", "a/..", "a/../b"] {
        let put = backup.put(key, ImageMediaType::Png, PNG).await;
        assert_eq!(put.unwrap_err().kind, InvalidRef, "{key}");
        assert_eq!(backup.get(key, 9).await.unwrap_err().kind, InvalidRef);
    }
}

#[tokio::test]
async fn each_answer_becomes_its_kind_of_failure() {
    let refused = "the photo store refused the access keys";
    let busy = "the photo store can't answer right now";
    let bucket = "the photo store has no such bucket";
    let redirect = "the photo store sent a redirect";
    let other = "the photo store refused the request";
    for (status, code, kind, message) in [
        ("404 Not Found", "NoSuchBucket", ReadFailed, bucket),
        (
            "404 Not Found",
            "NoSuchUpload",
            ReadFailed,
            "there is no S3 store at \"endpoint\"",
        ),
        ("401 Unauthorized", "InvalidToken", ReadFailed, refused),
        ("403 Forbidden", "AccessDenied", ReadFailed, refused),
        ("403 Forbidden", "InvalidAccessKeyId", ReadFailed, refused),
        (
            "403 Forbidden",
            "SignatureDoesNotMatch",
            ReadFailed,
            refused,
        ),
        (
            "403 Forbidden",
            "RequestTimeTooSkewed",
            ReadFailed,
            "the photo store refused the request's time",
        ),
        ("400 Bad Request", "RequestTimeout", Unavailable, busy),
        ("408 Request Timeout", "RequestTimeout", Unavailable, busy),
        ("423 Locked", "ResourceLocked", Unavailable, busy),
        ("425 Too Early", "TooEarly", Unavailable, busy),
        ("429 Too Many Requests", "SlowDown", Unavailable, busy),
        (
            "500 Internal Server Error",
            "InternalError",
            Unavailable,
            busy,
        ),
        ("503 Service Unavailable", "SlowDown", Unavailable, busy),
        ("544 Database Timeout", "DatabaseTimeout", Unavailable, busy),
        (
            "301 Moved Permanently",
            "PermanentRedirect",
            ReadFailed,
            redirect,
        ),
        (
            "400 Bad Request",
            "AuthorizationHeaderMalformed",
            ReadFailed,
            "the photo store is in another region",
        ),
        ("413 Payload Too Large", "EntityTooLarge", ReadFailed, other),
        (
            "415 Unsupported Media Type",
            "InvalidMimeType",
            ReadFailed,
            other,
        ),
        ("204 No Content", "", ReadFailed, other),
        ("206 Partial Content", "", ReadFailed, other),
    ] {
        let reply = if code.is_empty() {
            format!("HTTP/1.1 {status}\r\nconnection: close\r\n\r\n").into_bytes()
        } else {
            s3_error(status, code)
        };
        let shown = format!("({} {code}", &status[..3]);
        let shown = shown.trim_end();
        for error in [
            get(reply.clone(), 99).await.unwrap_err(),
            put(reply).await.unwrap_err(),
        ] {
            assert_eq!(error.kind, kind, "{status} {code}");
            assert!(error.message.starts_with(message), "{error}");
            assert!(error.message.contains(shown), "{shown} isn't in {error}");
            assert_no_secrets(&error.message);
            assert_no_secrets(&format!("{error:?}"));
        }
    }
}

#[tokio::test]
async fn a_photo_is_missing_only_when_the_store_says_so_to_a_get() {
    let missing = s3_error("404 Not Found", "NoSuchKey");
    assert_eq!(get(missing.clone(), 99).await.unwrap_err().kind, NotFound);
    assert_eq!(put(missing).await.unwrap_err().kind, ReadFailed);
    // A gateway's own 404 says nothing about the photo.
    for body in [
        &b""[..],
        br#"{"message":"no Route matched with those values"}"#,
    ] {
        let error = get(answer("404 Not Found", body), 99).await.unwrap_err();
        assert_eq!(error.kind, ReadFailed);
        assert!(error.message.contains("(404): check its path"), "{error}");
    }
}

#[tokio::test]
async fn only_letters_pass_for_an_error_code() {
    for code in [
        "",
        "AKIA1234",
        "a b",
        "&lt;x&gt;",
        "secret/one+1",
        &"x".repeat(65),
    ] {
        let error = get(s3_error("403 Forbidden", code), 99).await.unwrap_err();
        assert!(error.message.contains("(403):"), "{error}");
    }
    // One past the part of the body that is read.
    let late = [&vec![b' '; 256 * 1024][..], b"<Code>Late</Code>"].concat();
    let error = get(answer("403 Forbidden", &late), 99).await.unwrap_err();
    assert!(error.message.contains("(403):"), "{error}");
}

#[tokio::test]
async fn a_get_reads_no_more_than_it_may() {
    let limit = PNG.len() as u64;
    assert_eq!(get(answer("200 OK", PNG), limit).await.unwrap(), PNG);
    assert_eq!(get(unsized_answer(PNG), limit).await.unwrap(), PNG);
    for reply in [answer("200 OK", PNG), unsized_answer(PNG)] {
        let error = get(reply, limit - 1).await.unwrap_err();
        assert_eq!(error.kind, Corrupt);
        assert_no_secrets(&error.message);
    }

    // Neither waits for a body that never ends.
    let promised = b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n".to_vec();
    let chunked = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n".to_vec();
    for reply in [promised, chunked] {
        let store = open_store(reply).await;
        let started = Instant::now();
        let error = backup(&store).get(KEY, 4).await.unwrap_err();
        assert_eq!(error.kind, Corrupt);
        assert!(started.elapsed() < Duration::from_millis(TIMEOUT_MS / 2));
    }
}

/// The address of a store that sends `start` of an answer, then nothing,
/// with the connection open.
async fn open_store(start: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        receive(&mut socket).await;
        socket.write_all(&start).await.unwrap();
        std::future::pending::<()>().await;
    });
    address
}

#[tokio::test]
async fn a_redirect_isnt_followed() {
    let elsewhere = Store::new(Vec::new()).await;
    for status in [
        "301 Moved Permanently",
        "302 Found",
        "307 Temporary Redirect",
    ] {
        let reply = format!(
            "HTTP/1.1 {status}\r\nlocation: {}/x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            elsewhere.address
        );
        for error in [
            get(reply.clone().into(), 99).await.unwrap_err(),
            put(reply.into()).await.unwrap_err(),
        ] {
            assert_eq!(error.kind, ReadFailed);
            assert!(error.message.contains("redirect"), "{error}");
            assert_no_secrets(&error.message);
        }
    }
}

#[tokio::test]
async fn a_store_that_cant_be_reached_or_goes_quiet_is_unavailable() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let error = backup(&address).get(KEY, 99).await.unwrap_err();
    assert_eq!(error.message, "couldn't connect to the photo store");
    assert_eq!(error.kind, Unavailable);

    // An answer cut short.
    let cut = b"HTTP/1.1 200 OK\r\ncontent-length: 50\r\nconnection: close\r\n\r\nabc".to_vec();
    let error = get(cut, 99).await.unwrap_err();
    assert_eq!(error.message, "the connection to the photo store broke");
    assert_eq!(error.kind, Unavailable);

    // No answer, and one that stops in its body.
    for start in [
        &b""[..],
        b"HTTP/1.1 200 OK\r\ncontent-length: 50\r\n\r\nabc",
    ] {
        let address = open_store(start.to_vec()).await;
        let keys = Arc::new(Keys::new(KEY_ID, SECRET));
        let backup = S3Backup::new(config(&address, "photos", 200), keys).unwrap();
        let error = backup.get(KEY, 99).await.unwrap_err();
        assert_eq!(error.message, "the photo store took too long to answer");
        assert_eq!(error.kind, Unavailable);
    }
}

#[tokio::test]
async fn a_rotated_key_signs_the_next_request() {
    let store = Store::new(vec![answer("200 OK", b""); 2]).await;
    let keys = Keys::new(KEY_ID, SECRET);
    let config = config(&store.address, "photos", TIMEOUT_MS);
    let backup = S3Backup::new(config, Arc::new(keys.clone())).unwrap();
    backup.put(KEY, ImageMediaType::Png, PNG).await.unwrap();
    keys.set("S3_KEY_ID", Ok("KEYIDTWO2".into()));
    keys.set("S3_SECRET", Ok("secret-two".into()));
    backup.put(KEY, ImageMediaType::Png, PNG).await.unwrap();

    let received = store.received();
    received[0].assert_signed_by(KEY_ID, SECRET);
    received[1].assert_signed_by("KEYIDTWO2", "secret-two");
}

#[tokio::test]
async fn a_missing_or_broken_credential_is_named_and_never_quoted() {
    let store = Store::new(Vec::new()).await;
    let good = || Some(Ok("good".to_owned()));
    for (id, secret, named, kind) in [
        (None, good(), "S3_KEY_ID", ReadFailed),
        (good(), None, "S3_SECRET", ReadFailed),
        (
            good(),
            Some(Err(format!("it says {SECRET}"))),
            "S3_SECRET",
            Unavailable,
        ),
        // It can't be sent in a header.
        (
            Some(Ok(format!("{KEY_ID}\n"))),
            good(),
            "S3_KEY_ID",
            ReadFailed,
        ),
    ] {
        let keys = Keys::default();
        for (name, value) in [("S3_KEY_ID", id), ("S3_SECRET", secret)] {
            if let Some(value) = value {
                keys.set(name, value);
            }
        }
        let config = config(&store.address, "photos", TIMEOUT_MS);
        let backup = S3Backup::new(config, Arc::new(keys)).unwrap();
        let error = backup.get(KEY, 99).await.unwrap_err();
        assert_eq!(error.kind, kind, "{error}");
        assert!(error.message.contains(named), "{error}");
        assert_no_secrets(&error.message);
    }
}

#[tokio::test]
async fn the_plugin_provides_the_backup_and_shows_no_secret() {
    let store = Store::new(vec![answer("200 OK", PNG)]).await;
    let keys = Arc::new(Keys::new(KEY_ID, SECRET));
    let config = config(&store.address, "photos", TIMEOUT_MS);
    let backup = S3Backup::new(config.clone(), keys.clone()).unwrap();
    let plugin = AttachmentS3Plugin::new(config);
    for shown in [format!("{backup:?}"), format!("{plugin:?}")] {
        assert!(shown.contains("S3_KEY_ID"), "{shown}");
        for secret in [KEY_ID, SECRET] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
    assert_eq!(plugin.name(), "attachment-s3");
    let runtime = Runtime::start(vec![
        Box::new(plugin),
        Box::new(CredentialsPlugin::with(keys)),
    ])
    .await
    .unwrap();
    let provided = runtime.get::<dyn AttachmentBackup>();
    assert_eq!(provided.get(KEY, 99).await.unwrap(), PNG);
}
