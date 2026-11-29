//! Service tokens: the short-lived, purpose-scoped ES256 tokens Karaka and
//! an application's server send each other, and the user grant one may
//! carry. The contract is `docs/service-tokens.md`; this module is its Rust
//! side, signing and verifying, with the per-instance replay cache.
//!
//! The base64, SPKI and PKCS #8 pieces are `karaka-jws`, shared with the
//! browser credentials; the checks here are the contract's, not jose's.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use karaka_jws::{Algorithm, PublicKey, SigningKey, decode_url, encode_url};
use serde_json::{Map, Value, json};

/// A service token's `typ`.
pub const TOKEN_TYPE: &str = "karaka-service+jwt";
/// A grant's `typ`.
pub const GRANT_TYPE: &str = "karaka-grant+jwt";
/// The longest a service token may live, in seconds.
pub const MAX_LIFETIME: u64 = 60;
/// The longest a grant may live, in seconds.
pub const MAX_GRANT_LIFETIME: u64 = 900;
/// The clock skew a verifier allows, in seconds.
pub const SKEW: u64 = 10;
/// The largest token a verifier parses, in bytes.
pub const MAX_TOKEN_BYTES: usize = 12_000;

/// A signer or a recipient. Each deployment is its own party, with its own
/// id and key pair.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Party {
    /// A Karaka deployment, by its `karakaId`.
    Karaka(String),
    /// An application's deployment, by its `applicationId`.
    App(String),
}

impl Party {
    /// `karaka:<karakaId>` or `app:<applicationId>`, as `iss` and `sub`
    /// name it.
    pub fn name(&self) -> String {
        match self {
            Self::Karaka(id) => format!("karaka:{id}"),
            Self::App(id) => format!("app:{id}"),
        }
    }
}

/// A call's purpose, fixed by Karaka.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Purpose {
    /// Karaka calls the application's tool endpoint.
    Tools,
    /// Karaka calls the application's approval callback.
    Approvals,
    /// Karaka asks the application to admit a chat or a message.
    Admission,
    /// Karaka reports usage to the application.
    Usage,
    /// The application opens Karaka's assessment work stream.
    AssessmentWork,
    /// The application calls Karaka's delegated-access routes.
    DelegatedAccess,
    /// The application checks Karaka's session storage (`/v1/health`).
    Health,
    /// The application calls Karaka's chat API (application-http's `/v1`).
    Chats,
}

impl Purpose {
    pub const ALL: [Self; 8] = [
        Self::Tools,
        Self::Approvals,
        Self::Admission,
        Self::Usage,
        Self::AssessmentWork,
        Self::DelegatedAccess,
        Self::Health,
        Self::Chats,
    ];

    /// Its name, in `aud` and `purpose`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Approvals => "approvals",
            Self::Admission => "admission",
            Self::Usage => "usage",
            Self::AssessmentWork => "assessment-work",
            Self::DelegatedAccess => "delegated-access",
            Self::Health => "health",
            Self::Chats => "chats",
        }
    }

    /// Whether a token for it may carry a user grant.
    pub fn takes_grant(self) -> bool {
        matches!(self, Self::Tools | Self::Approvals)
    }

    /// Whether Karaka signs it; else the application does.
    pub fn signed_by_karaka(self) -> bool {
        !matches!(
            self,
            Self::AssessmentWork | Self::DelegatedAccess | Self::Health | Self::Chats
        )
    }
}

/// Why a token is refused. Each is logged by its code; the caller gets one
/// body for all of them. (`docs/service-tokens.md`, "Refusals".)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Missing,
    TooLarge,
    Malformed,
    Header,
    Key,
    Signature,
    Issuer,
    Audience,
    Time,
    Replayed,
    Grant,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "SERVICE_TOKEN_MISSING",
            Self::TooLarge => "SERVICE_TOKEN_TOO_LARGE",
            Self::Malformed => "SERVICE_TOKEN_MALFORMED",
            Self::Header => "SERVICE_TOKEN_HEADER",
            Self::Key => "SERVICE_TOKEN_KEY",
            Self::Signature => "SERVICE_TOKEN_SIGNATURE",
            Self::Issuer => "SERVICE_TOKEN_ISSUER",
            Self::Audience => "SERVICE_TOKEN_AUDIENCE",
            Self::Time => "SERVICE_TOKEN_TIME",
            Self::Replayed => "SERVICE_TOKEN_REPLAYED",
            Self::Grant => "SERVICE_TOKEN_GRANT",
        }
    }

    /// The one body every refusal answers with.
    pub const BODY: &'static str = r#"{"error":"invalid_service_token"}"#;
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for Refusal {}

/// A signer: its key and the `kid` that names it.
#[derive(Debug)]
pub struct Signer {
    pub kid: String,
    key: SigningKey,
}

impl Signer {
    pub fn new(kid: impl Into<String>, key: SigningKey) -> Self {
        Self {
            kid: kid.into(),
            key,
        }
    }

    /// A fresh service token from `signer` to `recipient` for `purpose`,
    /// with `grant` when the purpose takes one, issued at `now`. Every call
    /// makes a new `jti`, so a retry gets a fresh token, never the last
    /// one.
    ///
    /// # Errors
    ///
    /// A grant on a purpose that takes none, a purpose the signer's side
    /// doesn't sign, or a failed random source.
    pub fn sign(
        &self,
        signer: &Party,
        recipient: &Party,
        purpose: Purpose,
        grant: Option<&str>,
        now: u64,
    ) -> Result<String, String> {
        check_direction(signer, recipient, purpose).map_err(|_| {
            format!(
                "{} doesn't sign {} tokens for {}",
                signer.name(),
                purpose.name(),
                recipient.name()
            )
        })?;
        if grant.is_some() && !purpose.takes_grant() {
            return Err(format!("{} tokens carry no grant", purpose.name()));
        }
        let mut claims = json!({
            "iss": signer.name(),
            "sub": signer.name(),
            "aud": format!("{}:{}", recipient.name(), purpose.name()),
            "purpose": purpose.name(),
            "iat": now,
            "exp": now + MAX_LIFETIME,
            "jti": uuid()?,
        });
        if let Some(grant) = grant {
            claims["grant"] = json!(grant);
        }
        self.compact(TOKEN_TYPE, &claims)
    }

    /// A user grant: the application, `application`, signs it at admission
    /// for one request of one chat, living `lifetime` seconds.
    ///
    /// # Errors
    ///
    /// A lifetime over 900 s, an empty field, or a failed random source.
    pub fn issue_grant(
        &self,
        application: &str,
        grant: &Grant,
        now: u64,
        lifetime: u64,
    ) -> Result<String, String> {
        if lifetime == 0 || lifetime > MAX_GRANT_LIFETIME {
            return Err(format!(
                "a grant lives 1 to {MAX_GRANT_LIFETIME} seconds, not {lifetime}"
            ));
        }
        if [
            &grant.tenant_id,
            &grant.user_id,
            &grant.chat_id,
            &grant.request_id,
        ]
        .iter()
        .any(|field| field.is_empty())
        {
            return Err("a grant's tenant, user, chat and request must not be empty".into());
        }
        let app = Party::App(application.to_owned()).name();
        let claims = json!({
            "iss": app,
            "aud": app,
            "purpose": "grant",
            "iat": now,
            "exp": now + lifetime,
            "jti": uuid()?,
            "delegation": {
                "tenantId": grant.tenant_id,
                "userId": grant.user_id,
                "chatId": grant.chat_id,
                "requestId": grant.request_id,
            },
        });
        self.compact(GRANT_TYPE, &claims)
    }

    fn compact(&self, typ: &str, claims: &Value) -> Result<String, String> {
        let header = json!({ "alg": "ES256", "kid": self.kid, "typ": typ });
        let signing_input = format!(
            "{}.{}",
            encode_url(header.to_string().as_bytes()),
            encode_url(claims.to_string().as_bytes())
        );
        let signature = self.key.sign(signing_input.as_bytes())?;
        Ok(format!("{signing_input}.{}", encode_url(&signature)))
    }
}

/// What a grant delegates: one request of one user's chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub tenant_id: String,
    pub user_id: String,
    pub chat_id: String,
    pub request_id: String,
}

/// A verified service token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub jti: String,
    pub iat: u64,
    pub exp: u64,
    /// The grant, unopened, when the token carries one.
    pub grant: Option<String>,
}

/// The public keys a verifier trusts for one signer, by `kid`.
#[derive(Default)]
pub struct Keys {
    keys: HashMap<String, PublicKey>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys")
            .field("kids", &self.keys.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Keys {
    /// `{kid, publicKey}` pairs, SPKI PEM. Two during a rotation.
    ///
    /// # Errors
    ///
    /// A key that doesn't import as P-256, or a `kid` given twice.
    pub fn new<'a>(keys: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Self, String> {
        let mut out = HashMap::new();
        for (kid, pem) in keys {
            if kid.is_empty() {
                return Err("a key's kid must not be empty".into());
            }
            let key = karaka_jws::import(pem, Algorithm::Es256)
                .map_err(|error| format!("key \"{kid}\": {error}"))?;
            if out.insert(kid.to_owned(), key).is_some() {
                return Err(format!("key \"{kid}\" is listed twice"));
            }
        }
        Ok(Self { keys: out })
    }

    fn get(&self, kid: &str) -> Option<&PublicKey> {
        self.keys.get(kid)
    }
}

/// A verifier of one signer's tokens to one recipient, with its replay
/// cache. One per instance; the cache isn't shared.
#[derive(Debug)]
pub struct Verifier {
    signer: Party,
    recipient: Party,
    keys: Keys,
    seen: Mutex<HashMap<String, u64>>,
}

impl Verifier {
    pub fn new(signer: Party, recipient: Party, keys: Keys) -> Self {
        Self {
            signer,
            recipient,
            keys,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Checks `token` for `purpose` at `now`, in the contract's order, and
    /// remembers its `jti` once it passes.
    ///
    /// # Errors
    ///
    /// The first check it fails.
    pub fn verify(&self, token: &str, purpose: Purpose, now: u64) -> Result<Verified, Refusal> {
        if check_direction(&self.signer, &self.recipient, purpose).is_err() {
            return Err(Refusal::Audience);
        }
        let claims = check_jws(token, TOKEN_TYPE, &self.keys)?;
        let signer = self.signer.name();
        if text(&claims, "iss") != Some(signer.as_str())
            || text(&claims, "sub") != Some(signer.as_str())
        {
            return Err(Refusal::Issuer);
        }
        let audience = format!("{}:{}", self.recipient.name(), purpose.name());
        if text(&claims, "aud") != Some(audience.as_str())
            || text(&claims, "purpose") != Some(purpose.name())
        {
            return Err(Refusal::Audience);
        }
        let (iat, exp, jti) = check_time(&claims, now, MAX_LIFETIME)?;
        let grant = match claims.get("grant") {
            None => None,
            Some(Value::String(grant)) if purpose.takes_grant() && !grant.is_empty() => {
                Some(grant.clone())
            }
            Some(_) => return Err(Refusal::Grant),
        };
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.retain(|_, until| *until + SKEW >= now);
        if seen.contains_key(&jti) {
            return Err(Refusal::Replayed);
        }
        seen.insert(jti.clone(), exp);
        Ok(Verified {
            jti,
            iat,
            exp,
            grant,
        })
    }
}

/// Checks a grant the application, `application`, issued, at `now`: the
/// application's own check on a call that carries one. (Karaka carries
/// grants unopened.)
///
/// # Errors
///
/// Any check it fails, as [`Refusal::Grant`].
pub fn verify_grant(
    token: &str,
    application: &str,
    keys: &Keys,
    now: u64,
) -> Result<Grant, Refusal> {
    let grant = || Refusal::Grant;
    let claims = check_jws(token, GRANT_TYPE, keys).map_err(|_| grant())?;
    let app = Party::App(application.to_owned()).name();
    if text(&claims, "iss") != Some(app.as_str())
        || text(&claims, "aud") != Some(app.as_str())
        || text(&claims, "purpose") != Some("grant")
    {
        return Err(grant());
    }
    check_time(&claims, now, MAX_GRANT_LIFETIME).map_err(|_| grant())?;
    let Some(Value::Object(delegation)) = claims.get("delegation") else {
        return Err(grant());
    };
    let field = |name: &str| {
        text(delegation, name)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or(Refusal::Grant)
    };
    Ok(Grant {
        tenant_id: field("tenantId")?,
        user_id: field("userId")?,
        chat_id: field("chatId")?,
        request_id: field("requestId")?,
    })
}

/// The application a token's `iss` names (`app:<id>`), read without
/// any check: only to pick which application's keys verify it. Nothing
/// else may trust it.
pub fn unverified_application(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let claims = decode_url(payload).and_then(|bytes| object(&bytes))?;
    text(&claims, "iss")?
        .strip_prefix("app:")
        .map(str::to_owned)
}

/// Karaka signs Karaka-to-app purposes, the application the others.
fn check_direction(signer: &Party, recipient: &Party, purpose: Purpose) -> Result<(), ()> {
    match (signer, recipient, purpose.signed_by_karaka()) {
        (Party::Karaka(_), Party::App(_), true) | (Party::App(_), Party::Karaka(_), false) => {
            Ok(())
        }
        _ => Err(()),
    }
}

/// The size, shape, header and signature checks; gives the claims.
fn check_jws(token: &str, typ: &str, keys: &Keys) -> Result<Map<String, Value>, Refusal> {
    if token.is_empty() {
        return Err(Refusal::Missing);
    }
    if token.len() > MAX_TOKEN_BYTES {
        return Err(Refusal::TooLarge);
    }
    let parts: Vec<&str> = token.split('.').collect();
    let [protected, payload, signature] = parts[..] else {
        return Err(Refusal::Malformed);
    };
    let header = decode_url(protected)
        .and_then(|bytes| object(&bytes))
        .ok_or(Refusal::Malformed)?;
    let claims = decode_url(payload)
        .and_then(|bytes| object(&bytes))
        .ok_or(Refusal::Malformed)?;
    let signature = decode_url(signature).ok_or(Refusal::Malformed)?;
    if text(&header, "alg") != Some("ES256")
        || text(&header, "typ") != Some(typ)
        || ["jku", "x5u", "jwk", "x5c", "crit"]
            .iter()
            .any(|name| header.contains_key(*name))
    {
        return Err(Refusal::Header);
    }
    let kid = text(&header, "kid")
        .filter(|kid| !kid.is_empty())
        .ok_or(Refusal::Header)?;
    let key = keys.get(kid).ok_or(Refusal::Key)?;
    if !key.verify(format!("{protected}.{payload}").as_bytes(), &signature) {
        return Err(Refusal::Signature);
    }
    Ok(claims)
}

/// `iat`, `exp` and `jti`, within `lifetime` and the skew of `now`: `iat`
/// up to 10 s ahead, `exp` up to 10 s behind, both bounds inclusive.
fn check_time(
    claims: &Map<String, Value>,
    now: u64,
    lifetime: u64,
) -> Result<(u64, u64, String), Refusal> {
    let iat = claims
        .get("iat")
        .and_then(Value::as_u64)
        .ok_or(Refusal::Time)?;
    let exp = claims
        .get("exp")
        .and_then(Value::as_u64)
        .ok_or(Refusal::Time)?;
    let jti = text(claims, "jti")
        .filter(|jti| !jti.is_empty())
        .ok_or(Refusal::Time)?;
    if exp <= iat || exp - iat > lifetime || iat > now + SKEW || exp + SKEW < now {
        return Err(Refusal::Time);
    }
    Ok((iat, exp, jti.to_owned()))
}

fn text<'a>(map: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    map.get(name).and_then(Value::as_str)
}

fn object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// A `jti`: the one v4 helper every Karaka id uses.
fn uuid() -> Result<String, String> {
    karaka_jws::try_random_uuid().ok_or_else(|| "the random source failed".to_owned())
}
