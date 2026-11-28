//! The credential Karaka sends a service it calls on its own behalf, such
//! as the usage endpoint Play This Life's run policy delivers to.
//!
//! Play This Life signs a fresh short-lived ES256 token per request,
//! `signServiceCredential("karaka", purpose)` in
//! `server/agents/access/service-auth.ts`. Porting that is waiting on the
//! user (port-notes, "Service tokens between the app and Karaka"), so it
//! isn't here. [`ServiceCredentials`] is the seam such a signer will fill.
//!
//! [`FixedServiceCredential`] is a **stand-in** until then: one fixed
//! bearer to send, and one to accept, each a credential reference resolved
//! at every use, the same for every purpose. It is not Play This Life's
//! scheme: an app that verifies `karaka-service+jwt` tokens refuses what it
//! sends, and it accepts no token the app signs.

use std::fmt;
use std::sync::Arc;

use karaka_credentials::{CredentialRef, Credentials};
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

use crate::AuthFuture;

/// The tokens of calls between Karaka and a service: those Karaka signs,
/// and those a service's calls carry. (Play This Life:
/// `signServiceCredential` and `verifyServiceCredential` in
/// `server/agents/access/service-auth.ts`.)
pub trait ServiceCredentials: Send + Sync {
    /// The token, without `Bearer `, for `service` (the caller's name, such
    /// as `karaka`) and `purpose` (such as `usage`), asked for before each
    /// request.
    ///
    /// # Errors
    ///
    /// The signer isn't configured, or failed.
    fn sign<'a>(&'a self, service: &'a str, purpose: &'a str) -> AuthFuture<'a, String>;

    /// Whether `token`, a request's bearer, was signed by `service` (such
    /// as `app`) for `purpose` (such as `service-api`).
    ///
    /// # Errors
    ///
    /// The token isn't accepted, or the verifier isn't configured: either
    /// refuses the request.
    fn verify<'a>(
        &'a self,
        token: &'a str,
        service: &'a str,
        purpose: &'a str,
    ) -> AuthFuture<'a, ()>;
}

/// A stand-in: it signs with the value of one credential reference, and
/// accepts a bearer equal to another's, compared in constant time, the same
/// for every service and purpose. See the module docs.
pub struct FixedServiceCredential {
    signs: Option<CredentialRef>,
    accepts: Option<CredentialRef>,
    credentials: Arc<dyn Credentials>,
}

impl FixedServiceCredential {
    /// Neither signing nor accepting yet.
    pub fn new(credentials: Arc<dyn Credentials>) -> Self {
        Self {
            signs: None,
            accepts: None,
            credentials,
        }
    }

    /// Signs with `reference`'s value.
    pub fn signing(self, reference: CredentialRef) -> Self {
        Self {
            signs: Some(reference),
            ..self
        }
    }

    /// Accepts a bearer equal to `reference`'s value.
    pub fn accepting(self, reference: CredentialRef) -> Self {
        Self {
            accepts: Some(reference),
            ..self
        }
    }

    async fn value(&self, reference: Option<&CredentialRef>, role: &str) -> Result<String, String> {
        let Some(reference) = reference else {
            return Err(format!(
                "no service credential is configured to {role} with"
            ));
        };
        match self.credentials.resolve(reference).await? {
            Some(resolved) => Ok(resolved.value),
            None => Err(format!(
                "service credential \"{}\" is not configured",
                reference.as_str()
            )),
        }
    }
}

impl fmt::Debug for FixedServiceCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixedServiceCredential")
            .field("signs", &self.signs.as_ref().map(CredentialRef::as_str))
            .field("accepts", &self.accepts.as_ref().map(CredentialRef::as_str))
            .finish_non_exhaustive()
    }
}

impl ServiceCredentials for FixedServiceCredential {
    fn sign<'a>(&'a self, _service: &'a str, _purpose: &'a str) -> AuthFuture<'a, String> {
        Box::pin(self.value(self.signs.as_ref(), "sign"))
    }

    fn verify<'a>(
        &'a self,
        token: &'a str,
        _service: &'a str,
        _purpose: &'a str,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            let expected = self.value(self.accepts.as_ref(), "verify").await?;
            if crate::equal_secret(token, &expected) {
                Ok(())
            } else {
                Err("the service credential was not accepted".into())
            }
        })
    }
}

/// Provides [`ServiceCredentials`]: the stand-in over credential
/// references, which requires [`Credentials`], or a signer it is given.
pub struct ServiceCredentialsPlugin {
    source: Source,
}

enum Source {
    Fixed {
        signs: Option<CredentialRef>,
        accepts: Option<CredentialRef>,
    },
    Given(Arc<dyn ServiceCredentials>),
}

impl ServiceCredentialsPlugin {
    /// The stand-in: it signs with `signs`'s value and accepts `accepts`'s,
    /// each resolved at every use.
    pub fn fixed(signs: Option<CredentialRef>, accepts: Option<CredentialRef>) -> Self {
        Self {
            source: Source::Fixed { signs, accepts },
        }
    }

    pub fn with(credentials: Arc<dyn ServiceCredentials>) -> Self {
        Self {
            source: Source::Given(credentials),
        }
    }
}

impl fmt::Debug for ServiceCredentialsPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceCredentialsPlugin")
            .finish_non_exhaustive()
    }
}

impl Plugin for ServiceCredentialsPlugin {
    fn name(&self) -> &str {
        "service-credentials"
    }

    fn provides(&self) -> Vec<PortId> {
        vec![PortId::of::<dyn ServiceCredentials>()]
    }

    fn requires(&self) -> Vec<PortId> {
        match self.source {
            Source::Fixed { .. } => vec![PortId::of::<dyn Credentials>()],
            Source::Given(_) => Vec::new(),
        }
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let signer: Arc<dyn ServiceCredentials> = match &self.source {
            Source::Fixed { signs, accepts } => {
                let mut fixed = FixedServiceCredential::new(ctx.get::<dyn Credentials>());
                if let Some(signs) = signs {
                    fixed = fixed.signing(signs.clone());
                }
                if let Some(accepts) = accepts {
                    fixed = fixed.accepting(accepts.clone());
                }
                Arc::new(fixed)
            }
            Source::Given(signer) => Arc::clone(signer),
        };
        ctx.provide(signer);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use karaka_credentials::EnvCredentials;

    use super::*;

    #[tokio::test]
    async fn the_stand_in_resolves_its_reference_at_every_use() {
        let value = Arc::new(std::sync::Mutex::new(None::<String>));
        let seen = Arc::clone(&value);
        let credentials = EnvCredentials::with_lookup(Arc::new(move |name| {
            (name == "USAGE_TOKEN")
                .then(|| seen.lock().unwrap().clone())
                .flatten()
        }));
        let signer = FixedServiceCredential::new(Arc::new(credentials))
            .signing(CredentialRef::new("USAGE_TOKEN").unwrap())
            .accepting(CredentialRef::new("USAGE_TOKEN").unwrap());
        assert_eq!(
            signer.sign("karaka", "usage").await.unwrap_err(),
            "service credential \"USAGE_TOKEN\" is not configured"
        );
        *value.lock().unwrap() = Some("first".into());
        assert_eq!(signer.sign("karaka", "usage").await.unwrap(), "first");
        *value.lock().unwrap() = Some("rotated".into());
        assert_eq!(signer.sign("karaka", "usage").await.unwrap(), "rotated");
        // It accepts the value it is given, and nothing else.
        assert!(signer.verify("rotated", "app", "service-api").await.is_ok());
        assert_eq!(
            signer
                .verify("rotatee", "app", "service-api")
                .await
                .unwrap_err(),
            "the service credential was not accepted"
        );
        assert!(signer.verify("", "app", "service-api").await.is_err());
        let unset = FixedServiceCredential::new(Arc::new(EnvCredentials::new()));
        assert_eq!(
            unset.verify("x", "app", "service-api").await.unwrap_err(),
            "no service credential is configured to verify with"
        );
    }
}
