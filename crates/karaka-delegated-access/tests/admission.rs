//! The admission call against a stand-in application: what it sends, on
//! the service-token contract, and how each answer is taken. (Play This
//! Life: `admit` in `karaka/plugins/delegated-access/index.mjs`.)

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use karaka_browser_auth::BrowserCaller;
use karaka_delegated_access::{Admission, Failure};
use karaka_identity::{ApplicationId, ApplicationOwner, TenantId, UserId};
use karaka_jws::SigningKey;
use karaka_server_auth::ServiceTokens;
use karaka_server_auth::token::{Keys, Party, Purpose, Signer, Verifier};
use karaka_session::SessionId;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn caller(application: &str, expires_at: u64) -> BrowserCaller {
    BrowserCaller {
        owner: ApplicationOwner {
            application_id: ApplicationId::new(application),
            tenant_id: TenantId::new("tenant"),
            user_id: UserId::new("user"),
        },
        chat_id: SessionId::new("chat-1"),
        expires_at,
    }
}

/// Karaka `local`'s tokens on a fresh key, and the application's side
/// that checks them.
fn karaka() -> (Arc<ServiceTokens>, Verifier) {
    let key = SigningKey::from_pkcs8_der(&SigningKey::generate_pkcs8().unwrap()).unwrap();
    let app_side = Verifier::new(
        Party::Karaka("local".into()),
        Party::App("app".into()),
        Keys::new([("karaka-1", key.public_key_pem().as_str())]).unwrap(),
    );
    let tokens = ServiceTokens::new(
        Some("local"),
        Some(Signer::new("karaka-1", key)),
        Vec::new(),
    )
    .unwrap();
    (Arc::new(tokens), app_side)
}

/// A stand-in admission endpoint: answers each request with the next of
/// `answers`, and gives back the requests, head and body.
async fn application(answers: Vec<(u16, String)>) -> (Url, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://{}/api/agent/admission",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let read = socket.read(&mut chunk).await.unwrap();
                bytes.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&bytes).to_string();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if rest.len() >= length {
                        requests.push(text);
                        break;
                    }
                }
            }
            let reason = if status == 200 { "OK" } else { "Refused" };
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
        requests
    });
    (url, server)
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.split("\r\n").find_map(|line| {
        let (key, value) = line.split_once(": ")?;
        key.eq_ignore_ascii_case(name).then_some(value)
    })
}

fn now() -> u64 {
    now_ms() / 1000
}

#[tokio::test]
async fn admission_carries_the_admission_token_and_the_browser_credential() {
    let (tokens, app_side) = karaka();
    let owner = json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let (url, server) = application(vec![
        (
            200,
            json!({ "owner": owner, "toolCredential": "grant-1", "expiresAt": now_ms() + 60_000 })
                .to_string(),
        ),
        (200, json!({ "owner": owner }).to_string()),
    ])
    .await;
    let admission = Admission::new(url, "app".into(), tokens).unwrap();
    let body = json!({ "chatId": "chat-1", "requestId": "r1", "content": [{ "type": "text", "text": "hi" }] });
    let admitted = admission
        .admit(
            "browser-token",
            &caller("app", now_ms() + 60_000),
            "applicationPrompt",
            &body,
        )
        .await
        .unwrap();
    assert_eq!(admitted["toolCredential"], "grant-1");
    admission
        .admit(
            "browser-token",
            &caller("app", now_ms() + 60_000),
            "applicationCreate",
            &json!({}),
        )
        .await
        .unwrap();
    let requests = server.await.unwrap();
    for request in &requests {
        assert!(
            request.starts_with("POST /api/agent/admission HTTP/1.1\r\n"),
            "{request}"
        );
        let token = header(request, "authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        // A fresh `admission` token each call; the application takes each once.
        app_side.verify(token, Purpose::Admission, now()).unwrap();
        assert_eq!(
            header(request, "x-karaka-user-credential"),
            Some("Bearer browser-token")
        );
        assert_eq!(header(request, "content-type"), Some("application/json"));
    }
    let sent: Value = serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(sent, json!({ "method": "applicationPrompt", "body": body }));
}

#[tokio::test]
async fn each_answer_is_taken_as_play_this_life_takes_it() {
    let (tokens, _) = karaka();
    let owner = json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let (url, _server) = application(vec![
        (403, json!({ "error": "Daily message limit reached.", "code": "agent/limit" }).to_string()),
        (401, json!({}).to_string()),
        (200, json!({ "owner": { "applicationId": "app", "tenantId": "tenant", "userId": "someone" } }).to_string()),
        (200, json!({ "owner": owner }).to_string()),
        (200, "not json".to_owned()),
    ])
    .await;
    let admission = Admission::new(url, "app".into(), tokens).unwrap();
    let live = caller("app", now_ms() + 60_000);
    let admit = |caller: BrowserCaller| {
        let admission = &admission;
        async move {
            admission
                .admit("t", &caller, "applicationPrompt", &json!({}))
                .await
        }
    };
    let mut limit = Failure::new("Daily message limit reached.", 403);
    limit.code = Some("agent/limit".into());
    assert_eq!(admit(live.clone()).await.unwrap_err(), limit);
    assert_eq!(
        admit(live.clone()).await.unwrap_err(),
        Failure::new("Chat access denied.", 401)
    );
    assert_eq!(
        admit(live.clone()).await.unwrap_err(),
        Failure::new("Admission identity mismatch.", 403)
    );
    // The credential expired while the application decided.
    assert_eq!(
        admit(caller("app", now_ms() - 1)).await.unwrap_err(),
        Failure::new("Browser credential expired.", 401)
    );
    assert_eq!(admit(live.clone()).await.unwrap_err().status, None);
    // Another application's caller is refused before any call.
    assert_eq!(
        admit(caller("other", now_ms() + 60_000)).await.unwrap_err(),
        Failure::new("Tool application mismatch.", 403)
    );
}

#[tokio::test]
async fn without_a_signing_key_admission_fails_as_a_server_failure() {
    let tokens = Arc::new(ServiceTokens::new(None, None, Vec::new()).unwrap());
    let admission = Admission::new(
        Url::parse("http://127.0.0.1:1/admission").unwrap(),
        "app".into(),
        tokens,
    )
    .unwrap();
    let failure = admission
        .admit(
            "t",
            &caller("app", now_ms() + 60_000),
            "applicationCreate",
            &json!({}),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.status, None);
}
