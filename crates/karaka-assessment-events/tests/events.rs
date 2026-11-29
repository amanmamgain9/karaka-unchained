//! Assessment events: the save tool's push, the two routes, the streams,
//! and the doorbell. Play This Life has no spec for the plugin; these cases
//! follow its code. The doorbell's database case needs
//! `KARAKA_TEST_POSTGRES_URL`, a throwaway server's admin URL; without it
//! it says it was skipped.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::header::HeaderValue;
use http::{HeaderMap, Method, StatusCode};
use http_body_util::BodyExt;
use karaka_agent::{Agent, FrameListener, FrameListeners, FrameSubscription, InboxError, WhenIdle};
use karaka_assessment_events::{
    AssessmentEventsConfig, EventsVerifier, Routes, SAVE_TOOL, STREAMS_PER_PLAYER, Streams, ring,
};
use karaka_browser_auth::encode_url;
use karaka_identity::{ApplicationId, ApplicationOwner, KarakaIdentity, TenantId, UserId};
use karaka_jws::SigningKey;
use karaka_model::{ToolCall, ToolSchema};
use karaka_server_auth::ServiceTokens;
use karaka_server_auth::token::{Keys, Party, Purpose, Refusal, Signer};
use karaka_session::{CancelCause, SessionId, SessionStore, UserMessage};
use karaka_session_postgres::Tls;
use karaka_tools::{Tool, ToolFuture, ToolOutput, ToolRegistry, ToolRun};
use karaka_webserver::{Body, Response};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};

const ORIGIN: &str = "https://app.example";

fn config() -> AssessmentEventsConfig {
    let row = json!({
        "applicationId": "play-this-life", "tenantId": "play-this-life",
        "issuer": "https://app.example", "audience": "play-this-life-karaka",
        "keyId": "browser-v1", "origins": [ORIGIN, "http://localhost:3002"]
    });
    AssessmentEventsConfig::from_json(row.as_object().unwrap(), "row").unwrap()
}

/// An ES256 key, and its SPKI PEM with each newline written out, as an
/// environment variable holds it.
fn key() -> (EcdsaKeyPair, String) {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let mut der = vec![
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    der.extend_from_slice(key.public_key().as_ref());
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\\n{}\\n-----END PUBLIC KEY-----\\n",
        karaka_browser_auth::encode_standard(&der)
    );
    (key, pem)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn sign(key: &EcdsaKeyPair, header: Value, claims: Value) -> String {
    let message = format!(
        "{}.{}",
        encode_url(header.to_string().as_bytes()),
        encode_url(claims.to_string().as_bytes())
    );
    let signature = key
        .sign(&ring::rand::SystemRandom::new(), message.as_bytes())
        .unwrap();
    format!("{message}.{}", encode_url(signature.as_ref()))
}

fn claims(user: &str) -> Value {
    let now = now();
    json!({
        "applicationId": "play-this-life", "tenantId": "play-this-life", "userId": user,
        "iss": "https://app.example", "aud": "play-this-life-karaka:events",
        "iat": now, "exp": now + 600
    })
}

fn header() -> Value {
    json!({ "alg": "ES256", "kid": "browser-v1" })
}

/// The application's worker key, fresh for this test run: its signer,
/// and its SPKI PEM.
static WORKER_KEY: LazyLock<(Signer, String)> = LazyLock::new(|| {
    let der = SigningKey::generate_pkcs8().unwrap();
    let key = SigningKey::from_pkcs8_der(&der).unwrap();
    let public = key.public_key_pem();
    (Signer::new("worker-1", key), public)
});

/// A fresh `assessment-work` token from the application to `karaka:local`.
fn worker_token() -> String {
    WORKER_KEY
        .0
        .sign(
            &Party::App("play-this-life".into()),
            &Party::Karaka("local".into()),
            Purpose::AssessmentWork,
            None,
            now(),
        )
        .unwrap()
}

/// Karaka `local`'s service tokens, trusting the worker's key.
fn services() -> Arc<ServiceTokens> {
    let keys = Keys::new([("worker-1", WORKER_KEY.1.as_str())]).unwrap();
    Arc::new(
        ServiceTokens::new(Some("local"), None, vec![("play-this-life".into(), keys)]).unwrap(),
    )
}

/// The routes, accepting the worker's tokens, and the lines they log.
fn routes(pem: Option<&str>) -> (Routes, Arc<Streams>) {
    routes_logging(pem, Arc::default())
}

fn routes_logging(pem: Option<&str>, lines: Arc<Mutex<Vec<String>>>) -> (Routes, Arc<Streams>) {
    let streams = Streams::new();
    let verifier = EventsVerifier::new(&config(), pem).unwrap();
    let routes = Routes::new(
        Arc::clone(&streams),
        config().origins,
        verifier,
        services(),
        "play-this-life".into(),
        Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned())),
    );
    (routes, streams)
}

fn headers(pairs: &[(&'static str, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    map
}

fn header_of(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap().to_owned())
}

/// The next chunk of a stream, as text.
async fn chunk(body: &mut Body) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("a chunk in time")
        .expect("the stream is open")
        .unwrap();
    String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn the_browser_route_checks_the_origin_and_answers_preflight() {
    let (routes, _) = routes(None);
    for origin in [
        None,
        Some("https://evil.example"),
        Some("https://app.example/"),
    ] {
        let request = match origin {
            Some(origin) => headers(&[("origin", origin.into())]),
            None => HeaderMap::new(),
        };
        let response = routes.browser(&Method::GET, &request);
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin:?}");
        assert_eq!(header_of(&response, "access-control-allow-origin"), None);
    }
    let allowed = headers(&[("origin", ORIGIN.into())]);
    let preflight = routes.browser(&Method::OPTIONS, &allowed);
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    for (name, value) in [
        ("access-control-allow-origin", ORIGIN),
        ("vary", "Origin"),
        ("cache-control", "no-store"),
        ("access-control-allow-methods", "GET"),
        ("access-control-allow-headers", "authorization"),
    ] {
        assert_eq!(
            header_of(&preflight, name).as_deref(),
            Some(value),
            "{name}"
        );
    }
    let posted = routes.browser(&Method::POST, &allowed);
    assert_eq!(posted.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        header_of(&posted, "access-control-allow-origin").as_deref(),
        Some(ORIGIN)
    );
    // No key configured: nothing verifies.
    let (key, _) = key();
    let token = sign(&key, header(), claims("p1"));
    let request = headers(&[
        ("origin", ORIGIN.into()),
        ("authorization", format!("Bearer {token}")),
    ]);
    assert_eq!(
        routes.browser(&Method::GET, &request).status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_events_credential_opens_a_stream_and_others_are_refused() {
    let (key, pem) = key();
    let (routes, streams) = routes(Some(&pem));
    let open = |token: &str| {
        routes.browser(
            &Method::GET,
            &headers(&[
                ("origin", ORIGIN.into()),
                ("authorization", format!("Bearer {token}")),
            ]),
        )
    };
    let response = open(&sign(&key, header(), claims("p1")));
    assert_eq!(response.status(), StatusCode::OK);
    for (name, value) in [
        ("content-type", "text/event-stream"),
        ("x-accel-buffering", "no"),
        ("cache-control", "no-store"),
        ("access-control-allow-origin", ORIGIN),
        ("vary", "Origin"),
    ] {
        assert_eq!(header_of(&response, name).as_deref(), Some(value), "{name}");
    }
    let mut body = response.into_body();
    assert_eq!(chunk(&mut body).await, ": open\n\n");
    assert_eq!(streams.open("p1").1, 1);

    let with = |change: &dyn Fn(&mut Value)| {
        let mut claims = claims("p1");
        change(&mut claims);
        claims
    };
    let now = now();
    for (label, token) in [
        (
            "the chat audience",
            sign(
                &key,
                header(),
                with(&|c| c["aud"] = json!("play-this-life-karaka")),
            ),
        ),
        (
            "another kid",
            sign(
                &key,
                json!({ "alg": "ES256", "kid": "other" }),
                claims("p1"),
            ),
        ),
        (
            "no kid",
            sign(&key, json!({ "alg": "ES256" }), claims("p1")),
        ),
        (
            "another tenant",
            sign(&key, header(), with(&|c| c["tenantId"] = json!("other"))),
        ),
        (
            "another application",
            sign(
                &key,
                header(),
                with(&|c| c["applicationId"] = json!("other")),
            ),
        ),
        (
            "another issuer",
            sign(
                &key,
                header(),
                with(&|c| c["iss"] = json!("https://other.example")),
            ),
        ),
        (
            "no exp",
            sign(
                &key,
                header(),
                with(&|c| {
                    c.as_object_mut().unwrap().remove("exp");
                }),
            ),
        ),
        (
            "expired",
            sign(&key, header(), with(&|c| c["exp"] = json!(now - 1))),
        ),
        (
            "older than 1800 s",
            sign(
                &key,
                header(),
                with(&|c| {
                    c["iat"] = json!(now - 1801);
                    c["exp"] = json!(now + 60);
                }),
            ),
        ),
        (
            "a user that isn't a string",
            sign(&key, header(), with(&|c| c["userId"] = json!(7))),
        ),
        ("another key", sign(&self::key().0, header(), claims("p1"))),
    ] {
        assert_eq!(open(&token).status(), StatusCode::UNAUTHORIZED, "{label}");
    }
    let unsigned = routes.browser(
        &Method::GET,
        &headers(&[
            ("origin", ORIGIN.into()),
            ("authorization", "Basic x".into()),
        ]),
    );
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    drop(body);
}

#[tokio::test]
async fn a_player_holds_at_most_ten_streams_and_a_closed_one_is_gone() {
    let (key, pem) = key();
    let (routes, streams) = routes(Some(&pem));
    let token = sign(&key, header(), claims("p1"));
    let request = headers(&[
        ("origin", ORIGIN.into()),
        ("authorization", format!("Bearer {token}")),
    ]);
    let mut bodies: Vec<Body> = (0..STREAMS_PER_PLAYER)
        .map(|_| {
            let response = routes.browser(&Method::GET, &request);
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body()
        })
        .collect();
    let refused = routes.browser(&Method::GET, &request);
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        header_of(&refused, "access-control-allow-origin").as_deref(),
        Some(ORIGIN)
    );
    // Another player isn't counted against this one.
    let other = sign(&key, header(), claims("p2"));
    let other = routes.browser(
        &Method::GET,
        &headers(&[
            ("origin", ORIGIN.into()),
            ("authorization", format!("Bearer {other}")),
        ]),
    );
    assert_eq!(other.status(), StatusCode::OK);
    // A client that leaves frees its place.
    drop(bodies.pop());
    for _ in 0..100 {
        if streams.open("p1").1 < STREAMS_PER_PLAYER {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(streams.open("p1").1, STREAMS_PER_PLAYER - 1);
    assert_eq!(
        routes.browser(&Method::GET, &request).status(),
        StatusCode::OK
    );
}

#[tokio::test(start_paused = true)]
async fn an_open_stream_gets_a_heartbeat_every_25_seconds() {
    let (routes, streams) = self::routes(None);
    streams.listened();
    let response = routes
        .work(
            &Method::GET,
            &headers(&[("authorization", format!("Bearer {}", worker_token()))]),
        )
        .await;
    let mut body = response.into_body();
    assert_eq!(chunk(&mut body).await, ": open\n\n");
    tokio::time::advance(Duration::from_secs(25)).await;
    assert_eq!(chunk(&mut body).await, ": \n\n");
}

#[tokio::test]
async fn the_worker_route_needs_a_fresh_token_and_a_listening_doorbell() {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let (routes, streams) = routes_logging(None, Arc::clone(&lines));
    let posted = routes.work(&Method::POST, &HeaderMap::new()).await;
    assert_eq!(posted.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        header_of(&posted, "cache-control").as_deref(),
        Some("no-store")
    );
    let used = worker_token();
    let delegated = WORKER_KEY
        .0
        .sign(
            &Party::App("play-this-life".into()),
            &Party::Karaka("local".into()),
            Purpose::DelegatedAccess,
            None,
            now(),
        )
        .unwrap();
    let other = SigningKey::from_pkcs8_der(&SigningKey::generate_pkcs8().unwrap()).unwrap();
    let forged = Signer::new("worker-1", other)
        .sign(
            &Party::App("play-this-life".into()),
            &Party::Karaka("local".into()),
            Purpose::AssessmentWork,
            None,
            now(),
        )
        .unwrap();
    let cases = [
        (None, "SERVICE_TOKEN_MISSING"),
        (Some("Bearer wrong".to_owned()), "SERVICE_TOKEN_MALFORMED"),
        (Some(worker_token()), "SERVICE_TOKEN_MISSING"),
        (
            Some(format!("Bearer  {}", worker_token())),
            "SERVICE_TOKEN_MISSING",
        ),
        (
            Some(format!("Bearer {delegated}")),
            "SERVICE_TOKEN_AUDIENCE",
        ),
        (Some(format!("Bearer {forged}")), "SERVICE_TOKEN_SIGNATURE"),
    ];
    for (authorization, code) in &cases {
        let request = match authorization {
            Some(value) => headers(&[("authorization", value.clone())]),
            None => HeaderMap::new(),
        };
        let refused = routes.work(&Method::GET, &request).await;
        assert_eq!(
            refused.status(),
            StatusCode::UNAUTHORIZED,
            "{authorization:?}"
        );
        assert_eq!(
            header_of(&refused, "cache-control").as_deref(),
            Some("no-store")
        );
        assert_eq!(
            header_of(&refused, "content-type").as_deref(),
            Some("application/json")
        );
        let body = refused.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, Refusal::BODY.as_bytes(), "{authorization:?}");
        assert_eq!(
            lines.lock().unwrap().pop().as_deref(),
            Some(format!("Assessment worker's service token refused: {code}").as_str()),
            "{authorization:?}"
        );
    }
    // Accepted while the doorbell isn't listening: 503, and the token is
    // spent.
    let request = headers(&[("authorization", format!("bearer {used}"))]);
    let waiting = routes.work(&Method::GET, &request).await;
    assert_eq!(waiting.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!streams.listened());
    let replayed = routes.work(&Method::GET, &request).await;
    assert_eq!(replayed.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        lines.lock().unwrap().pop().as_deref(),
        Some("Assessment worker's service token refused: SERVICE_TOKEN_REPLAYED")
    );
    // A fresh one opens the stream.
    let request = headers(&[("authorization", format!("Bearer {}", worker_token()))]);
    let response = routes.work(&Method::GET, &request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, "content-type").as_deref(),
        Some("text/event-stream")
    );
    let mut body = response.into_body();
    assert_eq!(chunk(&mut body).await, ": open\n\n");
    streams.wake();
    assert_eq!(chunk(&mut body).await, "data: {\"work\":true}\n\n");
}

struct Stub {
    id: SessionId,
    frames: FrameListeners,
}

impl Agent for Stub {
    fn id(&self) -> &SessionId {
        &self.id
    }
    fn followup(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn steer(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn inject(&self, _: UserMessage) -> Result<(), InboxError> {
        Ok(())
    }
    fn cancel(&self, _: CancelCause) {}
    fn when_idle(&self) -> WhenIdle<'_> {
        Box::pin(async {})
    }
    fn subscribe(&self, listener: FrameListener) -> FrameSubscription {
        self.frames.subscribe(listener)
    }
}

/// The save tool, answering `text`.
struct Save(String, bool);

impl Tool for Save {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: SAVE_TOOL.into(),
            description: "save".into(),
            parameters: r#"{"type":"object","properties":{}}"#.into(),
        }
    }
    fn execute<'a>(&'a self, _: Value, _: ToolRun) -> ToolFuture<'a> {
        let output = if self.1 {
            ToolOutput::error(self.0.clone())
        } else {
            ToolOutput::ok(self.0.clone())
        };
        Box::pin(async move { output })
    }
}

const RUN: &str = "0123abcd-0123-4567-89ab-0123456789ab";

/// A runtime with the plugin, and a chat owned by `user`.
async fn saving(
    text: &str,
    failed: bool,
    user: &str,
) -> (
    karaka_kernel::Runtime,
    Arc<dyn Agent>,
    Arc<Mutex<Vec<String>>>,
) {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&lines);
    let runtime = karaka_kernel::Runtime::start(vec![
        Box::new(karaka_session::SessionsPlugin),
        Box::new(karaka_system_prompt::SystemPromptPlugin::new(
            karaka_system_prompt::SystemPromptConfig::default(),
        )),
        Box::new(karaka_tools::ToolsPlugin),
        Box::new(karaka_identity::KarakaIdentityPlugin::new()),
        Box::new(
            karaka_assessment_events::AssessmentEventsPlugin::new(config()).on_log(Arc::new(
                move |line: &str| heard.lock().unwrap().push(line.to_owned()),
            )),
        ),
    ])
    .await
    .unwrap();
    let _ = runtime
        .get::<ToolRegistry>()
        .register(Arc::new(Save(text.into(), failed)))
        .unwrap();
    let id = SessionId::new("chat");
    let owner = ApplicationOwner {
        application_id: ApplicationId::new("play-this-life"),
        tenant_id: TenantId::new("play-this-life"),
        user_id: UserId::new(user),
    };
    let identity = runtime.get::<KarakaIdentity>();
    identity.reserve(&id, &owner).await.unwrap();
    let session = runtime.get::<SessionStore>().open_or_create(id.clone());
    identity.bind(&session, &owner).await.unwrap();
    let agent: Arc<dyn Agent> = Arc::new(Stub {
        id,
        frames: FrameListeners::new(),
    });
    (runtime, agent, lines)
}

fn worker(player: &str) -> String {
    format!("assessment:{}:{RUN}", encode_url(player.as_bytes()))
}

async fn save(runtime: &karaka_kernel::Runtime, agent: &Arc<dyn Agent>) -> ToolOutput {
    let call = ToolCall {
        id: "s1".into(),
        name: SAVE_TOOL.into(),
        arguments: "{}".into(),
    };
    runtime
        .get::<ToolRegistry>()
        .execute(&call, Some(Arc::clone(agent)))
        .await
}

#[tokio::test]
async fn a_saves_push_reaches_only_its_players_streams_and_never_the_agent() {
    let saved =
        r#"{"occurrenceId":"o1","push":{"reward":3,"player":{"xp":10}},"localTime":"09:00"}"#;
    let (runtime, agent, lines) = saving(saved, false, &worker("player-1")).await;
    let streams = runtime.get::<Streams>();
    // A stream of the player's, and one of another player's, opened
    // through the routes' streams.
    let (key, pem) = key();
    let routes = Routes::new(
        Arc::clone(&streams),
        config().origins,
        EventsVerifier::new(&config(), Some(&pem)).unwrap(),
        services(),
        "play-this-life".into(),
        Arc::new(|_: &str| {}),
    );
    let open = |user: &str| {
        let token = sign(&key, header(), claims(user));
        routes
            .browser(
                &Method::GET,
                &headers(&[
                    ("origin", ORIGIN.into()),
                    ("authorization", format!("Bearer {token}")),
                ]),
            )
            .into_body()
    };
    let mut mine = open("player-1");
    let mut theirs = open("player-2");
    assert_eq!(chunk(&mut mine).await, ": open\n\n");
    assert_eq!(chunk(&mut theirs).await, ": open\n\n");

    let result = save(&runtime, &agent).await;
    assert!(!result.is_error);
    assert_eq!(
        result.content,
        r#"{"occurrenceId":"o1","localTime":"09:00"}"#
    );
    assert!(!result.content.contains("reward"));
    assert_eq!(
        chunk(&mut mine).await,
        "data: {\"reward\":3,\"player\":{\"xp\":10}}\n\n"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), theirs.frame())
            .await
            .is_err(),
        "another player's stream got the push"
    );
    assert!(lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_push_that_cant_be_sent_is_still_taken_out() {
    let saved = r#"{"ok":true,"push":{"reward":1}}"#;
    // An owner that isn't an assessment worker.
    let (runtime, agent, lines) = saving(saved, false, "user-1").await;
    let result = save(&runtime, &agent).await;
    assert_eq!(result.content, r#"{"ok":true}"#);
    assert_eq!(
        *lines.lock().unwrap(),
        ["Assessment push failed. A assessment attempt identity is required."]
    );
    // A failed save is left as it is.
    let (runtime, agent, _) = saving(saved, true, &worker("p")).await;
    let result = save(&runtime, &agent).await;
    assert!(result.is_error);
    assert_eq!(result.content, saved);
}

#[tokio::test]
async fn a_refused_doorbell_says_it_will_retry() {
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&lines);
    ring(
        Streams::new(),
        "postgres://u:p@127.0.0.1:1/d".into(),
        Tls::Off,
        Arc::new(move |line: &str| heard.lock().unwrap().push(line.to_owned())),
    );
    for _ in 0..100 {
        if !lines.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let line = lines.lock().unwrap()[0].clone();
    assert!(
        line.starts_with("Assessment doorbell is unavailable; retrying in 10 s. "),
        "{line}"
    );
}

/// A NOTIFY wakes a worker, and a lost connection made again wakes it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notify_wakes_a_worker_and_so_does_a_reconnect() {
    let Some(url) = std::env::var("KARAKA_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.is_empty())
    else {
        eprintln!(
            "skipped a_notify_wakes_a_worker_and_so_does_a_reconnect: set KARAKA_TEST_POSTGRES_URL to a throwaway Postgres's admin URL to run it"
        );
        return;
    };
    let (admin, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let (routes, streams) = routes(None);
    ring(
        Arc::clone(&streams),
        url.clone(),
        Tls::Off,
        Arc::new(|_: &str| {}),
    );
    for _ in 0..200 {
        if streams.is_listening() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(streams.is_listening());
    let response = routes
        .work(
            &Method::GET,
            &headers(&[("authorization", format!("Bearer {}", worker_token()))]),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    assert_eq!(chunk(&mut body).await, ": open\n\n");
    admin.batch_execute("NOTIFY assessment_work").await.unwrap();
    assert_eq!(chunk(&mut body).await, "data: {\"work\":true}\n\n");
    // Another channel's notification doesn't.
    admin.batch_execute("NOTIFY other_work").await.unwrap();
    admin
        .batch_execute("NOTIFY assessment_work, 'x'")
        .await
        .unwrap();
    assert_eq!(chunk(&mut body).await, "data: {\"work\":true}\n\n");
    // The doorbell's connection is cut; when it listens again, the worker
    // is woken, since a notification may have been missed.
    admin
        .batch_execute(
            "select pg_terminate_backend(pid) from pg_stat_activity \
             where application_name = 'karaka-assessment-events'",
        )
        .await
        .unwrap();
    assert_eq!(chunk(&mut body).await, "data: {\"work\":true}\n\n");
    admin.batch_execute("NOTIFY assessment_work").await.unwrap();
    assert_eq!(chunk(&mut body).await, "data: {\"work\":true}\n\n");
}
