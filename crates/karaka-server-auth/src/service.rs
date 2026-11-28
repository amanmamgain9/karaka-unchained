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
//! bearer, a credential reference resolved at every use, the same for
//! every purpose. It is not Play This Life's scheme, and an app that
//! verifies `karaka-service+jwt` tokens refuses it.

use std::fmt;
use std::sync::Arc;

use karaka_credentials::{CredentialRef, Credentials};
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

use crate::AuthFuture;

/// Signs the bearer token for one call to a service. (Play This Life:
/// `signServiceCredential(service, purpose)`.)
pub trait ServiceCredentials: Send + Sync {
    /// The token, without `Bearer `, for `service` (the caller's name, such
    /// as `karaka`) and `purpose` (such as `usage`), asked for before each
    /// request.
    ///
    /// # Errors
    ///
    /// The signer isn't configured, or failed.
    fn sign<'a>(&'a self, service: &'a str, purpose: &'a str) -> AuthFuture<'a, String>;
}

/// A stand-in signer: the value of one credential reference, for every
/// service and purpose. See the module docs.
pub struct FixedServiceCredential {
    reference: CredentialRef,
    credentials: Arc<dyn Credentials>,
}

impl FixedServiceCredential {
    pub fn new(reference: CredentialRef, credentials: Arc<dyn Credentials>) -> Self {
        Self {
            reference,
            credentials,
        }
    }
}

impl fmt::Debug for FixedServiceCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixedServiceCredential")
            .field("reference", &self.reference.as_str())
            .finish_non_exhaustive()
    }
}

impl ServiceCredentials for FixedServiceCredential {
    fn sign<'a>(&'a self, _service: &'a str, _purpose: &'a str) -> AuthFuture<'a, String> {
        Box::pin(async move {
            match self.credentials.resolve(&self.reference).await? {
                Some(resolved) => Ok(resolved.value),
                None => Err(format!(
                    "service credential \"{}\" is not configured",
                    self.reference.as_str()
                )),
            }
        })
    }
}

/// Provides [`ServiceCredentials`]: the stand-in over a credential
/// reference, which requires [`Credentials`], or a signer it is given.
pub struct ServiceCredentialsPlugin {
    source: Source,
}

enum Source {
    Fixed(CredentialRef),
    Given(Arc<dyn ServiceCredentials>),
}

impl ServiceCredentialsPlugin {
    /// The stand-in: the value of `reference`, resolved at every use.
    pub fn fixed(reference: CredentialRef) -> Self {
        Self {
            source: Source::Fixed(reference),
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
            Source::Fixed(_) => vec![PortId::of::<dyn Credentials>()],
            Source::Given(_) => Vec::new(),
        }
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let signer: Arc<dyn ServiceCredentials> = match &self.source {
            Source::Fixed(reference) => Arc::new(FixedServiceCredential::new(
                reference.clone(),
                ctx.get::<dyn Credentials>(),
            )),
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
        let signer = FixedServiceCredential::new(
            CredentialRef::new("USAGE_TOKEN").unwrap(),
            Arc::new(credentials),
        );
        assert_eq!(
            signer.sign("karaka", "usage").await.unwrap_err(),
            "service credential \"USAGE_TOKEN\" is not configured"
        );
        *value.lock().unwrap() = Some("first".into());
        assert_eq!(signer.sign("karaka", "usage").await.unwrap(), "first");
        *value.lock().unwrap() = Some("rotated".into());
        assert_eq!(signer.sign("karaka", "usage").await.unwrap(), "rotated");
    }
}
