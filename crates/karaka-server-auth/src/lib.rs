//! Server-to-server authentication: which application server a request
//! comes from, and what to send that application's MCP endpoint. (Karaka's
//! own: `@karaka-ai/server-auth`, `server-auth/src/index.ts`.)
//!
//! [`ServerAuth`] is the seam; [`BearerServerAuth`] is Karaka's default,
//! one shared bearer per direction per application, each a credential
//! reference resolved at every use, so a rotated value applies to the next
//! request. Another scheme, such as Play This Life's delegated access,
//! is another [`ServerAuth`], given to [`ServerAuthPlugin::with`].
//!
//! [`ServiceCredentials`] (`service.rs`) is the service tokens of calls
//! that aren't a user's, as `docs/service-tokens.md` has them: Karaka's
//! usage deliveries, the assessment worker's stream. The row's
//! `karakaId`, `signingKeyId`, `signingKeyCredential` and each
//! application's `publicKeys` configure them; Karaka's own row has none of
//! these.
//!
//! Karaka passes an `AbortSignal` to both calls; here dropping the future
//! cancels it, so `server authentication cancelled` has nowhere to appear.

mod authority;
mod service;
pub mod token;

pub use authority::{ChatAuthority, ToolAuthority, tool_authority, with_tool_authority};

pub use service::{
    PublicKeyConfig, PublicKeySource, ServiceCredentials, ServiceCredentialsPlugin,
    ServiceTokenConfig, ServiceTokens, SigningKeyConfig,
};

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use karaka_credentials::{CredentialRef, Credentials};
use karaka_identity::ApplicationId;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};
use serde_json::Value;

use token::Purpose;

/// A verified application server. (Karaka: `AuthenticatedApplication`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedApplication {
    /// The application whose credential alone matched.
    pub application_id: ApplicationId,
}

/// What a [`ServerAuth`] call resolves to; the error is its message.
pub type AuthFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The port, used for inbound chat and outbound tool traffic both.
/// (Karaka: `ServerAuth`.)
pub trait ServerAuth: Send + Sync {
    /// Verifies a whole inbound `Authorization` header: the application,
    /// or `None` when it doesn't verify. (Karaka: `authenticate`.)
    ///
    /// # Errors
    ///
    /// The credential provider failed.
    fn authenticate<'a>(
        &'a self,
        authorization: Option<&'a str>,
    ) -> AuthFuture<'a, Option<AuthenticatedApplication>>;

    /// The whole `Authorization` header for one application's MCP
    /// endpoint. (Karaka: `authorizeTools`.)
    ///
    /// # Errors
    ///
    /// The application is unknown, its credential isn't configured, or the
    /// provider failed.
    fn authorize_tools<'a>(&'a self, application: &'a ApplicationId) -> AuthFuture<'a, String>;
}

/// One application and its two credentials, each rotated on its own.
/// (Karaka: `ApplicationCredentialConfig`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationCredentialConfig {
    pub id: String,
    /// The reference inbound chat requests must bear; `None` for an
    /// application with public keys, whose chat requests bear `chats`
    /// service tokens instead.
    pub chat_credential: Option<String>,
    /// The reference sent to the application's MCP endpoint; `None` for an
    /// application with public keys, which gets a `tools` service token
    /// for each request, carrying the call's grant.
    pub tool_credential: Option<String>,
}

/// (Karaka: `BearerServerAuth`'s `Config`.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BearerConfig {
    pub applications: Vec<ApplicationCredentialConfig>,
}

impl BearerConfig {
    /// Reads Karaka's row config: `applications`, a list of mappings each
    /// with `id`, `chatCredential` and `toolCredential`, all required, as
    /// its schema has them. A key it doesn't know is refused; the
    /// service-token keys are known, and read by [`ServerAuthConfig`]. The
    /// values are checked when the provider is made.
    ///
    /// # Errors
    ///
    /// A missing or misshapen field, said with `at`.
    pub fn from_json(value: &Value, at: &str) -> Result<Self, String> {
        ServerAuthConfig::from_json(value, at).map(|config| config.bearer)
    }
}

/// The whole `server-auth` row: Karaka's bearers, and the service-token
/// keys `docs/service-tokens.md` adds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerAuthConfig {
    pub bearer: BearerConfig,
    pub tokens: ServiceTokenConfig,
}

/// The row's keys besides `applications`.
const TOKEN_KEYS: [&str; 3] = ["karakaId", "signingKeyId", "signingKeyCredential"];

impl ServerAuthConfig {
    /// Reads the row: Karaka's `applications` (see
    /// [`BearerConfig::from_json`]), each optionally with `publicKeys`, a
    /// list of `{ kid, publicKey }` or `{ kid, publicKeyCredential }`; and
    /// `karakaId`, with `signingKeyId` and `signingKeyCredential` together.
    /// A signing key is only ever a credential reference, never inline.
    /// Inline public keys are imported now.
    ///
    /// # Errors
    ///
    /// A missing or misshapen field, said with `at`.
    pub fn from_json(value: &Value, at: &str) -> Result<Self, String> {
        let Value::Object(map) = value else {
            return Err(format!("{at} must be a mapping"));
        };
        if let Some(key) = map
            .keys()
            .find(|key| *key != "applications" && !TOKEN_KEYS.contains(&key.as_str()))
        {
            return Err(format!("{at}: unknown key \"{key}\""));
        }
        let text = |map: &serde_json::Map<String, Value>, key: &str, at: &str| match map.get(key) {
            Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
            Some(Value::String(_)) => Err(format!("{at}: \"{key}\" must not be empty")),
            None | Some(Value::Null) => Ok(None),
            Some(_) => Err(format!("{at}: \"{key}\" must be a string")),
        };
        let reference = |name: String, at: &str| {
            CredentialRef::new(&name).map_err(|error| format!("{at}: {error}"))
        };
        let karaka_id = text(map, "karakaId", at)?;
        let signing = match (
            text(map, "signingKeyId", at)?,
            text(map, "signingKeyCredential", at)?,
        ) {
            (Some(kid), Some(credential)) => Some(SigningKeyConfig {
                kid,
                credential: reference(credential, at)?,
            }),
            (None, None) => None,
            _ => {
                return Err(format!(
                    "{at}: \"signingKeyId\" and \"signingKeyCredential\" go together"
                ));
            }
        };
        let Some(Value::Array(rows)) = map.get("applications") else {
            return Err(format!("{at} needs \"applications\", a list"));
        };
        let mut applications = Vec::new();
        let mut keyed = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let at = format!("{at}: application {}", index + 1);
            let Value::Object(row) = row else {
                return Err(format!("{at} must be a mapping"));
            };
            const KEYS: [&str; 4] = ["id", "chatCredential", "toolCredential", "publicKeys"];
            if let Some(key) = row.keys().find(|key| !KEYS.contains(&key.as_str())) {
                return Err(format!("{at}: unknown key \"{key}\""));
            }
            let field = |key: &str| match row.get(key) {
                Some(Value::String(text)) => Ok(text.clone()),
                None | Some(Value::Null) => Err(format!("{at} needs \"{key}\"")),
                Some(_) => Err(format!("{at}: \"{key}\" must be a string")),
            };
            let id = field("id")?;
            let keys = match row.get("publicKeys") {
                None | Some(Value::Null) => None,
                Some(Value::Array(keys)) => Some(keys),
                Some(_) => return Err(format!("{at}: \"publicKeys\" must be a list")),
            };
            // One way in to the chat API: a fixed secret, or `chats` tokens
            // from the application's keys, never both.
            let chat_credential = match (row.get("chatCredential"), keys) {
                (None | Some(Value::Null), Some(_)) => None,
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "{at}: an application with \"publicKeys\" calls the chat API with \
                         `chats` service tokens, so it has no \"chatCredential\""
                    ));
                }
                (_, None) => Some(field("chatCredential")?),
            };
            // And one way to its tool endpoint: a fixed secret, or `tools`
            // tokens Karaka signs, carrying the call's grant.
            let tool_credential = match (row.get("toolCredential"), keys) {
                (None | Some(Value::Null), Some(_)) => None,
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "{at}: an application with \"publicKeys\" gets `tools` service tokens \
                         on its tool endpoint, so it has no \"toolCredential\""
                    ));
                }
                (_, None) => Some(field("toolCredential")?),
            };
            applications.push(ApplicationCredentialConfig {
                id: id.clone(),
                chat_credential,
                tool_credential,
            });
            let Some(keys) = keys else {
                continue;
            };
            let mut configs = Vec::new();
            for (number, key) in keys.iter().enumerate() {
                let at = format!("{at}: public key {}", number + 1);
                let Value::Object(key) = key else {
                    return Err(format!("{at} must be a mapping"));
                };
                const KEYS: [&str; 3] = ["kid", "publicKey", "publicKeyCredential"];
                if let Some(name) = key.keys().find(|name| !KEYS.contains(&name.as_str())) {
                    return Err(format!("{at}: unknown key \"{name}\""));
                }
                let kid = text(key, "kid", &at)?.ok_or(format!("{at} needs \"kid\""))?;
                let source = match (
                    text(key, "publicKey", &at)?,
                    text(key, "publicKeyCredential", &at)?,
                ) {
                    (Some(pem), None) => {
                        token::Keys::new([(kid.as_str(), pem.as_str())])
                            .map_err(|error| format!("{at}: {error}"))?;
                        PublicKeySource::Inline(pem)
                    }
                    (None, Some(name)) => PublicKeySource::Credential(reference(name, &at)?),
                    _ => {
                        return Err(format!(
                            "{at} needs one of \"publicKey\" and \"publicKeyCredential\""
                        ));
                    }
                };
                if configs
                    .iter()
                    .any(|known: &PublicKeyConfig| known.kid == kid)
                {
                    return Err(format!("{at}: key \"{kid}\" is listed twice"));
                }
                configs.push(PublicKeyConfig { kid, source });
            }
            keyed.push((id, configs));
        }
        if karaka_id.is_none() && (signing.is_some() || !keyed.is_empty()) {
            return Err(format!(
                "{at}: service-token keys need \"karakaId\", this deployment's id, which signs \
                 Karaka's tokens and is the audience of the applications'"
            ));
        }
        Ok(Self {
            bearer: BearerConfig { applications },
            tokens: ServiceTokenConfig {
                karaka_id,
                signing,
                applications: keyed,
            },
        })
    }
}

struct Application {
    id: ApplicationId,
    /// `None` for an application that calls with `chats` tokens.
    chat: Option<CredentialRef>,
    /// `None` for an application that gets `tools` tokens.
    tool: Option<CredentialRef>,
}

/// The shared-bearer provider. (Karaka: `BearerServerAuth`.) An
/// application with public keys is verified by its `chats` service token
/// instead ([`BearerServerAuth::with_tokens`]).
pub struct BearerServerAuth {
    applications: Vec<Application>,
    credentials: Arc<dyn Credentials>,
    tokens: Option<Arc<dyn ServiceCredentials>>,
    log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl BearerServerAuth {
    /// # Errors
    ///
    /// In Karaka's words: an empty or repeated application id, or a
    /// credential that isn't a reference.
    pub fn new(config: &BearerConfig, credentials: Arc<dyn Credentials>) -> Result<Self, String> {
        let mut applications: Vec<Application> = Vec::new();
        for application in &config.applications {
            if application.id.is_empty() {
                return Err("server-auth: application id must not be empty".into());
            }
            if applications
                .iter()
                .any(|known| known.id.as_str() == application.id)
            {
                return Err(format!(
                    "server-auth: duplicate application id \"{}\"",
                    application.id
                ));
            }
            applications.push(Application {
                id: ApplicationId::new(&application.id),
                chat: application
                    .chat_credential
                    .as_deref()
                    .map(CredentialRef::new)
                    .transpose()
                    .map_err(|error| error.to_string())?,
                tool: application
                    .tool_credential
                    .as_deref()
                    .map(CredentialRef::new)
                    .transpose()
                    .map_err(|error| error.to_string())?,
            });
        }
        Ok(Self {
            applications,
            credentials,
            tokens: None,
            log: Arc::new(|_: &str| {}),
        })
    }

    /// A fresh `tools` token to `application`, carrying the grant of the
    /// call being polled. (Play This Life: `authorizeCallback(…, "tools")`,
    /// its `delegation`.)
    fn sign_tools(&self, application: &ApplicationId) -> Result<String, String> {
        let Some(tokens) = &self.tokens else {
            return Err(format!(
                "server-auth: application \"{application}\" needs service tokens to call its tools"
            ));
        };
        let authority = tool_authority();
        if authority
            .as_ref()
            .is_some_and(|authority| authority.application_id != application.as_str())
        {
            return Err("Tool application mismatch.".into());
        }
        let grant = authority.as_ref().map(|authority| authority.grant.as_str());
        let token = tokens.sign(application.as_str(), Purpose::Tools, grant)?;
        Ok(format!("Bearer {token}"))
    }

    /// Verifies the applications without a chat credential by their
    /// `chats` service tokens, and signs the `tools` tokens of those
    /// without a tool credential, from `tokens`; refusals are logged to
    /// `log`.
    pub fn with_tokens(
        self,
        tokens: Arc<dyn ServiceCredentials>,
        log: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        Self {
            tokens: Some(tokens),
            log,
            ..self
        }
    }
}

impl fmt::Debug for BearerServerAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerServerAuth")
            .field(
                "applications",
                &self
                    .applications
                    .iter()
                    .map(|application| application.id.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl ServerAuth for BearerServerAuth {
    /// Two applications sharing the supplied value verify neither.
    fn authenticate<'a>(
        &'a self,
        authorization: Option<&'a str>,
    ) -> AuthFuture<'a, Option<AuthenticatedApplication>> {
        Box::pin(async move {
            let Some(supplied) = authorization.and_then(bearer_token) else {
                return Ok(None);
            };
            // A token naming an application with keys is that
            // application's to verify; nothing else is trusted from it.
            if let Some(tokens) = &self.tokens
                && let Some(named) = token::unverified_application(supplied)
                && let Some(application) = self.applications.iter().find(|application| {
                    application.chat.is_none() && application.id.as_str() == named
                })
            {
                return Ok(
                    match tokens.verify(supplied, application.id.as_str(), Purpose::Chats) {
                        Ok(_) => Some(AuthenticatedApplication {
                            application_id: application.id.clone(),
                        }),
                        Err(refusal) => {
                            (self.log)(&format!(
                                "Chat API's service token refused: {}",
                                refusal.code()
                            ));
                            None
                        }
                    },
                );
            }
            let mut matched = None;
            for application in &self.applications {
                let Some(chat) = &application.chat else {
                    continue;
                };
                let configured = self.credentials.resolve(chat).await?;
                if let Some(configured) = configured
                    && equal_secret(supplied, &configured.value)
                {
                    if matched.is_some() {
                        return Ok(None);
                    }
                    matched = Some(AuthenticatedApplication {
                        application_id: application.id.clone(),
                    });
                }
            }
            Ok(matched)
        })
    }

    fn authorize_tools<'a>(&'a self, application: &'a ApplicationId) -> AuthFuture<'a, String> {
        Box::pin(async move {
            let Some(found) = self
                .applications
                .iter()
                .find(|candidate| candidate.id == *application)
            else {
                return Err(format!(
                    "server-auth: unknown application \"{application}\""
                ));
            };
            let Some(tool) = &found.tool else {
                return self.sign_tools(application);
            };
            match self.credentials.resolve(tool).await? {
                Some(configured) => Ok(format!("Bearer {}", configured.value)),
                None => Err(format!(
                    "server-auth: tool credential for application \"{application}\" is not configured"
                )),
            }
        })
    }
}

/// The token of `Bearer <token>`, the scheme in any case, one space, and a
/// token with no whitespace. (Karaka: `bearerToken`, `/^Bearer ([^\s]+)$/iu`.)
pub fn bearer_token(authorization: &str) -> Option<&str> {
    let scheme = authorization.get(..7)?;
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = &authorization[7..];
    // JavaScript's `\s` is Unicode's White_Space and the BOM.
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c == '\u{feff}') {
        return None;
    }
    Some(token)
}

/// Compares in time that depends only on the lengths. (Karaka:
/// `equalSecret`, `timingSafeEqual` on equal lengths.)
fn equal_secret(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let difference = left
        .iter()
        .zip(right)
        .fold(0_u8, |difference, (l, r)| difference | (l ^ r));
    std::hint::black_box(difference) == 0
}

/// Provides [`ServerAuth`]: the shared-bearer provider over the runtime's
/// [`Credentials`], or a provider of the host's own. (Karaka: the
/// `server-auth` row.)
pub struct ServerAuthPlugin {
    source: Source,
}

enum Source {
    Bearer(BearerConfig, bool, Arc<dyn Fn(&str) + Send + Sync>),
    Given(Arc<dyn ServerAuth>),
}

impl ServerAuthPlugin {
    pub fn bearer(config: BearerConfig) -> Self {
        Self {
            source: Source::Bearer(config, false, Arc::new(|_: &str| {})),
        }
    }

    /// The shared-bearer provider, verifying the applications without a
    /// chat credential by their `chats` tokens, which requires
    /// [`ServiceCredentials`]; refusals are logged to `log`.
    pub fn bearer_and_tokens(config: BearerConfig, log: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        Self {
            source: Source::Bearer(config, true, log),
        }
    }

    pub fn with(auth: Arc<dyn ServerAuth>) -> Self {
        Self {
            source: Source::Given(auth),
        }
    }
}

impl Plugin for ServerAuthPlugin {
    fn name(&self) -> &str {
        "server-auth"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn ServerAuth>()]
    }

    fn requires(&self) -> Vec<PortId> {
        match self.source {
            Source::Bearer(_, false, _) => vec![PortId::of::<dyn Credentials>()],
            Source::Bearer(_, true, _) => vec![
                PortId::of::<dyn Credentials>(),
                PortId::of::<dyn ServiceCredentials>(),
            ],
            Source::Given(_) => Vec::new(),
        }
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let auth: Arc<dyn ServerAuth> = match &self.source {
            Source::Bearer(config, tokens, log) => {
                let auth = BearerServerAuth::new(config, ctx.get::<dyn Credentials>())?;
                Arc::new(if *tokens {
                    auth.with_tokens(ctx.get::<dyn ServiceCredentials>(), Arc::clone(log))
                } else {
                    auth
                })
            }
            Source::Given(auth) => Arc::clone(auth),
        };
        ctx.provide::<dyn ServerAuth>(auth);
        Ok(())
    }
}
