//! The shared-bearer provider. (Karaka: `server-auth/tests/authentication.spec.ts`.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use karaka_credentials::{CredentialFuture, CredentialRef, Credentials, ResolvedCredential};
use karaka_identity::ApplicationId;
use karaka_server_auth::token::{Keys, Party, Purpose, Signer};
use karaka_server_auth::{
    ApplicationCredentialConfig, AuthenticatedApplication, BearerConfig, BearerServerAuth,
    ServerAuth, ServerAuthConfig, ServiceTokens, bearer_token,
};

/// Values the test sets, and how many resolves were made.
#[derive(Default)]
struct Fixture {
    values: Mutex<HashMap<String, String>>,
    resolves: AtomicUsize,
    fail: Mutex<bool>,
}

impl Credentials for Fixture {
    fn resolve<'a>(&'a self, reference: &'a CredentialRef) -> CredentialFuture<'a> {
        Box::pin(async move {
            self.resolves.fetch_add(1, Ordering::SeqCst);
            if *self.fail.lock().unwrap() {
                return Err("provider unavailable".into());
            }
            Ok(self
                .values
                .lock()
                .unwrap()
                .get(reference.as_str())
                .map(|value| ResolvedCredential {
                    value: value.clone(),
                    source: "fixture".into(),
                }))
        })
    }
}

fn application(id: &str, chat: &str, tool: &str) -> ApplicationCredentialConfig {
    ApplicationCredentialConfig {
        id: id.into(),
        chat_credential: Some(chat.into()),
        tool_credential: Some(tool.into()),
    }
}

fn applications() -> Vec<ApplicationCredentialConfig> {
    vec![
        application("app", "CHAT", "TOOLS"),
        application("other", "OTHER_CHAT", "OTHER_TOOLS"),
    ]
}

fn fixture(values: &[(&str, &str)]) -> (Arc<Fixture>, BearerServerAuth) {
    let credentials = Arc::new(Fixture::default());
    for (name, value) in values {
        credentials
            .values
            .lock()
            .unwrap()
            .insert((*name).into(), (*value).into());
    }
    let auth = BearerServerAuth::new(
        &BearerConfig {
            applications: applications(),
        },
        Arc::clone(&credentials) as _,
    )
    .unwrap();
    (credentials, auth)
}

fn app(id: &str) -> Option<AuthenticatedApplication> {
    Some(AuthenticatedApplication {
        application_id: ApplicationId::new(id),
    })
}

#[tokio::test]
async fn inbound_and_outbound_credentials_stay_separate_and_rotate() {
    let (credentials, auth) = fixture(&[("CHAT", "inbound"), ("TOOLS", "outbound")]);
    assert_eq!(
        auth.authenticate(Some("Bearer inbound")).await,
        Ok(app("app"))
    );
    assert_eq!(auth.authenticate(Some("Bearer outbound")).await, Ok(None));
    let id = ApplicationId::new("app");
    assert_eq!(auth.authorize_tools(&id).await.unwrap(), "Bearer outbound");
    {
        let mut values = credentials.values.lock().unwrap();
        values.insert("CHAT".into(), "rotated-inbound".into());
        values.insert("TOOLS".into(), "rotated-outbound".into());
    }
    assert_eq!(auth.authenticate(Some("Bearer inbound")).await, Ok(None));
    assert_eq!(
        auth.authenticate(Some("bearer rotated-inbound")).await,
        Ok(app("app"))
    );
    assert_eq!(
        auth.authorize_tools(&id).await.unwrap(),
        "Bearer rotated-outbound"
    );
}

#[tokio::test]
async fn malformed_authorization_is_denied_without_resolving() {
    let (credentials, auth) = fixture(&[("CHAT", "inbound"), ("TOOLS", "outbound")]);
    for header in [
        None,
        Some(""),
        Some("Basic inbound"),
        Some("Bearer"),
        Some("Bearer  inbound"),
        Some("Bearer inbound extra"),
    ] {
        assert_eq!(auth.authenticate(header).await, Ok(None), "{header:?}");
    }
    assert_eq!(credentials.resolves.load(Ordering::SeqCst), 0);
    assert_eq!(bearer_token("BEARER token"), Some("token"));
    assert_eq!(bearer_token("Bearer tok\u{a0}en"), None);
}

#[tokio::test]
async fn ambiguous_and_absent_credentials_are_denied() {
    let (_, auth) = fixture(&[("CHAT", "shared"), ("OTHER_CHAT", "shared")]);
    assert_eq!(auth.authenticate(Some("Bearer shared")).await, Ok(None));
    assert_eq!(auth.authenticate(Some("Bearer unknown")).await, Ok(None));
    assert_eq!(
        auth.authorize_tools(&ApplicationId::new("app")).await,
        Err("server-auth: tool credential for application \"app\" is not configured".into())
    );
    assert_eq!(
        auth.authorize_tools(&ApplicationId::new("unknown")).await,
        Err("server-auth: unknown application \"unknown\"".into())
    );
}

#[test]
fn bad_configurations_are_refused_at_construction() {
    let construct = |applications: Vec<ApplicationCredentialConfig>| {
        BearerServerAuth::new(&BearerConfig { applications }, Arc::new(Fixture::default()))
            .map(|_| ())
    };
    let mut doubled = applications();
    doubled.extend(applications());
    assert_eq!(
        construct(doubled),
        Err("server-auth: duplicate application id \"app\"".into())
    );
    assert_eq!(
        construct(vec![application("", "CHAT", "TOOLS")]),
        Err("server-auth: application id must not be empty".into())
    );
    assert_eq!(
        construct(vec![application("app", "not a reference", "TOOLS")]),
        Err("credential ref \"not a reference\" must match /^[A-Za-z_][A-Za-z0-9_]*$/".into())
    );
}

#[tokio::test]
async fn a_provider_failure_propagates() {
    let (credentials, auth) = fixture(&[("CHAT", "inbound"), ("TOOLS", "outbound")]);
    *credentials.fail.lock().unwrap() = true;
    assert_eq!(
        auth.authenticate(Some("Bearer inbound")).await,
        Err("provider unavailable".into())
    );
    assert_eq!(
        auth.authorize_tools(&ApplicationId::new("app")).await,
        Err("provider unavailable".into())
    );
}

#[test]
fn the_row_config_reads_karakas_shape() {
    use serde_json::json;

    let config = BearerConfig::from_json(
        &json!({ "applications": [{ "id": "app", "chatCredential": "CHAT", "toolCredential": "TOOLS" }] }),
        "row",
    )
    .unwrap();
    assert_eq!(config.applications, [application("app", "CHAT", "TOOLS")]);
    for (value, message) in [
        (json!({}), "row needs \"applications\", a list"),
        (
            json!({ "applications": [], "extra": 1 }),
            "row: unknown key \"extra\"",
        ),
        (
            json!({ "applications": [{ "id": "app", "chatCredential": "CHAT" }] }),
            "row: application 1 needs \"toolCredential\"",
        ),
        (
            json!({ "applications": [{ "id": 1, "chatCredential": "C", "toolCredential": "T" }] }),
            "row: application 1: \"id\" must be a string",
        ),
        (
            json!({ "applications": [{ "id": "app", "toolCredential": "T" }] }),
            "row: application 1 needs \"chatCredential\"",
        ),
        (
            json!({ "karakaId": "local", "applications": [{ "id": "app", "toolCredential": "T", "publicKeys": [] }] }),
            "row: application 1: an application with \"publicKeys\" gets `tools` service tokens on its tool endpoint, so it has no \"toolCredential\"",
        ),
        (
            json!({ "karakaId": "local", "applications": [{ "id": "app", "chatCredential": "C", "toolCredential": "T", "publicKeys": [] }] }),
            "row: application 1: an application with \"publicKeys\" calls the chat API with `chats` service tokens, so it has no \"chatCredential\"",
        ),
    ] {
        assert_eq!(BearerConfig::from_json(&value, "row").unwrap_err(), message);
    }
}

/// An application with keys calls the chat API with `chats` tokens; one
/// without keeps its fixed secret, beside it.
#[tokio::test]
async fn an_application_with_keys_is_verified_by_its_chats_token() {
    let row = ServerAuthConfig::from_json(
        &serde_json::json!({ "karakaId": "local", "applications": [
            { "id": "keyed", "publicKeys": [{ "kid": "k", "publicKeyCredential": "K" }] },
            { "id": "plain", "chatCredential": "CHAT", "toolCredential": "T" },
        ] }),
        "row",
    )
    .unwrap();
    assert_eq!(row.bearer.applications[0].chat_credential, None);
    let key =
        karaka_jws::SigningKey::from_pkcs8_der(&karaka_jws::SigningKey::generate_pkcs8().unwrap())
            .unwrap();
    let keys = Keys::new([("k", key.public_key_pem().as_str())]).unwrap();
    let tokens =
        Arc::new(ServiceTokens::new(Some("local"), None, vec![("keyed".into(), keys)]).unwrap());
    let credentials = Arc::new(Fixture::default());
    credentials
        .values
        .lock()
        .unwrap()
        .insert("CHAT".into(), "plain-secret".into());
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&lines);
    let auth = BearerServerAuth::new(&row.bearer, credentials)
        .unwrap()
        .with_tokens(
            tokens,
            Arc::new(move |line: &str| heard.lock().unwrap().push(line.into())),
        );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let app = Signer::new("k", key);
    let sign = |purpose| {
        app.sign(
            &Party::App("keyed".into()),
            &Party::Karaka("local".into()),
            purpose,
            None,
            now,
        )
        .unwrap()
    };
    let chats = sign(Purpose::Chats);
    let bearer = |token: &str| format!("Bearer {token}");
    assert_eq!(
        auth.authenticate(Some(&bearer(&chats))).await.unwrap(),
        Some(AuthenticatedApplication {
            application_id: ApplicationId::new("keyed")
        })
    );
    // Once only; another purpose's token isn't one.
    assert_eq!(
        auth.authenticate(Some(&bearer(&chats))).await.unwrap(),
        None
    );
    assert_eq!(
        auth.authenticate(Some(&bearer(&sign(Purpose::Health))))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        *lines.lock().unwrap(),
        [
            "Chat API's service token refused: SERVICE_TOKEN_REPLAYED",
            "Chat API's service token refused: SERVICE_TOKEN_AUDIENCE"
        ]
    );
    // The application without keys keeps its secret.
    assert_eq!(
        auth.authenticate(Some("Bearer plain-secret"))
            .await
            .unwrap(),
        Some(AuthenticatedApplication {
            application_id: ApplicationId::new("plain")
        })
    );
    assert_eq!(
        auth.authenticate(Some("Bearer nothing")).await.unwrap(),
        None
    );
}

/// An application with keys gets a fresh `tools` token on every request,
/// carrying the grant of the call it serves, and none outside a call.
#[tokio::test]
async fn an_application_with_keys_gets_tools_tokens_with_the_calls_grant() {
    use karaka_server_auth::token::Verifier;
    use karaka_server_auth::{ToolAuthority, with_tool_authority};

    let row = ServerAuthConfig::from_json(
        &serde_json::json!({ "karakaId": "local", "signingKeyId": "karaka-1", "signingKeyCredential": "KEY",
            "applications": [{ "id": "keyed", "publicKeys": [{ "kid": "k", "publicKeyCredential": "K" }] }] }),
        "row",
    )
    .unwrap();
    assert_eq!(row.bearer.applications[0].tool_credential, None);
    let karaka =
        karaka_jws::SigningKey::from_pkcs8_der(&karaka_jws::SigningKey::generate_pkcs8().unwrap())
            .unwrap();
    let app_side = Verifier::new(
        Party::Karaka("local".into()),
        Party::App("keyed".into()),
        Keys::new([("karaka-1", karaka.public_key_pem().as_str())]).unwrap(),
    );
    let tokens = Arc::new(
        ServiceTokens::new(
            Some("local"),
            Some(Signer::new("karaka-1", karaka)),
            vec![("keyed".into(), Keys::default())],
        )
        .unwrap(),
    );
    let auth = BearerServerAuth::new(&row.bearer, Arc::new(Fixture::default()))
        .unwrap()
        .with_tokens(tokens, Arc::new(|_: &str| {}));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let id = ApplicationId::new("keyed");
    let verified = |header: String| {
        app_side
            .verify(header.strip_prefix("Bearer ").unwrap(), Purpose::Tools, now)
            .unwrap()
    };
    // The connection's own requests: no grant.
    assert_eq!(
        verified(auth.authorize_tools(&id).await.unwrap()).grant,
        None
    );
    let authority = |application: &str| ToolAuthority {
        application_id: application.into(),
        grant: "grant-1".into(),
    };
    let header = with_tool_authority(authority("keyed"), auth.authorize_tools(&id))
        .await
        .unwrap();
    assert_eq!(verified(header).grant.as_deref(), Some("grant-1"));
    assert_eq!(
        with_tool_authority(authority("other"), auth.authorize_tools(&id))
            .await
            .unwrap_err(),
        "Tool application mismatch."
    );
}
