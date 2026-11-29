//! The service tokens of calls between Karaka and an application's server
//! that aren't a user's: the usage Karaka delivers, the assessment worker's
//! stream it serves. The contract is `docs/service-tokens.md`; the tokens
//! themselves are [`crate::token`].
//!
//! [`ServiceCredentials`] is the seam; [`ServiceTokens`] is Karaka's side
//! of the contract, configured by the `server-auth` row's `karakaId`,
//! `signingKeyId` and `signingKeyCredential`, and each application's
//! `publicKeys` ([`ServiceTokenConfig`]). Its keys are read once, when the
//! runtime starts: a rotation names a new `kid`, which is a config change
//! anyway (the spec's "Keys").

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use karaka_credentials::{CredentialRef, Credentials};
use karaka_jws::SigningKey;
use karaka_kernel::{BoxError, Plugin, PluginContext, PortId};

use crate::token::{Keys, Party, Purpose, Refusal, Signer, Verified, Verifier};

/// The tokens of calls between Karaka and an application's server: those
/// Karaka signs, and those an application's calls carry. (Play This Life:
/// `signServiceCredential` and `verifyServiceCredential` in
/// `server/agents/access/service-auth.ts`; the contract replaces them.)
pub trait ServiceCredentials: Send + Sync {
    /// A fresh token, without `Bearer `, from this Karaka to
    /// `application` for `purpose`, carrying `grant` when the purpose takes
    /// one. Ask for one before every attempt, a retry too: a token is
    /// never sent twice.
    ///
    /// # Errors
    ///
    /// No signing key is configured, the purpose isn't one Karaka signs,
    /// or the random source failed.
    fn sign(
        &self,
        application: &str,
        purpose: Purpose,
        grant: Option<&str>,
    ) -> Result<String, String>;

    /// Checks `token`, a request's bearer, as one `application` signed for
    /// `purpose` to this Karaka, and remembers its `jti`.
    ///
    /// # Errors
    ///
    /// The first check it fails. The caller answers every refusal with
    /// 401 and [`Refusal::BODY`], and logs the code.
    fn verify(&self, token: &str, application: &str, purpose: Purpose)
    -> Result<Verified, Refusal>;
}

/// Karaka's signing key: its `kid`, and the credential reference whose
/// value is the PKCS #8 PEM. (`signingKeyId`, `signingKeyCredential`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningKeyConfig {
    pub kid: String,
    pub credential: CredentialRef,
}

/// Where an application's public key comes from: the SPKI PEM itself, or
/// a credential reference whose value is. (`publicKey`,
/// `publicKeyCredential`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicKeySource {
    Inline(String),
    Credential(CredentialRef),
}

/// One `{ kid, publicKey | publicKeyCredential }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKeyConfig {
    pub kid: String,
    pub source: PublicKeySource,
}

/// The `server-auth` row's service-token keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceTokenConfig {
    /// This deployment's id: `karaka:<id>` signs, and is the audience.
    pub karaka_id: Option<String>,
    pub signing: Option<SigningKeyConfig>,
    /// Each application's public keys, by application id, in row order;
    /// an application without `publicKeys` isn't here.
    pub applications: Vec<(String, Vec<PublicKeyConfig>)>,
}

impl ServiceTokenConfig {
    /// Reads the keys with `credentials` and makes the signer and the
    /// verifiers.
    ///
    /// # Errors
    ///
    /// A credential that isn't configured, or a key that doesn't import.
    /// No message quotes a key.
    pub async fn resolve(&self, credentials: &dyn Credentials) -> Result<ServiceTokens, String> {
        let signer = match &self.signing {
            Some(signing) => {
                let key = read_pem(credentials, &signing.credential, "signing key").await?;
                let key = SigningKey::from_pkcs8_pem(&key).map_err(|error| {
                    format!(
                        "server-auth: signing key credential \"{}\": {error}",
                        signing.credential.as_str()
                    )
                })?;
                Some(Signer::new(&signing.kid, key))
            }
            None => None,
        };
        let mut applications = Vec::new();
        for (id, keys) in &self.applications {
            let mut pems = Vec::new();
            for key in keys {
                let value = match &key.source {
                    PublicKeySource::Inline(pem) => pem.clone(),
                    PublicKeySource::Credential(reference) => {
                        read_pem(
                            credentials,
                            reference,
                            &format!("application \"{id}\" public key"),
                        )
                        .await?
                    }
                };
                pems.push((key.kid.as_str(), value));
            }
            let keys = Keys::new(pems.iter().map(|(kid, pem)| (*kid, pem.as_str())))
                .map_err(|error| format!("server-auth: application \"{id}\": {error}"))?;
            applications.push((id.clone(), keys));
        }
        ServiceTokens::new(self.karaka_id.as_deref(), signer, applications)
    }
}

/// A PEM from a credential reference, its escaped newlines restored, as
/// Play This Life reads one from the environment (`service-auth.ts`,
/// `pem.replaceAll("\\n", "\n")`).
async fn read_pem(
    credentials: &dyn Credentials,
    reference: &CredentialRef,
    what: &str,
) -> Result<String, String> {
    match credentials.resolve(reference).await? {
        Some(resolved) => Ok(resolved.value.replace("\\n", "\n")),
        None => Err(format!(
            "server-auth: {what} credential \"{}\" is not configured",
            reference.as_str()
        )),
    }
}

/// Karaka's side of the contract: its signer, and a verifier, with its
/// replay cache, per application.
pub struct ServiceTokens {
    karaka: Option<Party>,
    signer: Option<Signer>,
    verifiers: HashMap<String, Verifier>,
}

impl ServiceTokens {
    /// `karaka_id` signs with `signer` and is the audience of every
    /// application's keys.
    ///
    /// # Errors
    ///
    /// A signer or keys without a Karaka id, or an application given
    /// twice.
    pub fn new(
        karaka_id: Option<&str>,
        signer: Option<Signer>,
        applications: Vec<(String, Keys)>,
    ) -> Result<Self, String> {
        let karaka = karaka_id.map(|id| Party::Karaka(id.to_owned()));
        if karaka.is_none() && (signer.is_some() || !applications.is_empty()) {
            return Err(
                "server-auth: service tokens need \"karakaId\", the deployment that signs them \
                 and is their audience"
                    .into(),
            );
        }
        let mut verifiers = HashMap::new();
        for (id, keys) in applications {
            let verifier = Verifier::new(
                Party::App(id.clone()),
                karaka.clone().expect("checked above"),
                keys,
            );
            if verifiers.insert(id.clone(), verifier).is_some() {
                return Err(format!("server-auth: duplicate application id \"{id}\""));
            }
        }
        Ok(Self {
            karaka,
            signer,
            verifiers,
        })
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    }
}

impl fmt::Debug for ServiceTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceTokens")
            .field("karaka", &self.karaka.as_ref().map(Party::name))
            .field("signs", &self.signer.as_ref().map(|signer| &signer.kid))
            .field("applications", &self.verifiers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ServiceCredentials for ServiceTokens {
    fn sign(
        &self,
        application: &str,
        purpose: Purpose,
        grant: Option<&str>,
    ) -> Result<String, String> {
        let (Some(karaka), Some(signer)) = (&self.karaka, &self.signer) else {
            return Err(format!(
                "server-auth: no signing key is configured to sign {} tokens with",
                purpose.name()
            ));
        };
        signer.sign(
            karaka,
            &Party::App(application.to_owned()),
            purpose,
            grant,
            Self::now(),
        )
    }

    /// An application with no keys refuses every token as
    /// `SERVICE_TOKEN_KEY`, as the contract has an unconfigured verifier.
    fn verify(
        &self,
        token: &str,
        application: &str,
        purpose: Purpose,
    ) -> Result<Verified, Refusal> {
        match self.verifiers.get(application) {
            Some(verifier) => verifier.verify(token, purpose, Self::now()),
            None if token.is_empty() => Err(Refusal::Missing),
            None => Err(Refusal::Key),
        }
    }
}

/// Provides [`ServiceCredentials`]: [`ServiceTokens`] from the row's keys,
/// read through [`Credentials`] at setup, or a provider it is given.
pub struct ServiceCredentialsPlugin {
    source: Source,
}

enum Source {
    Tokens(ServiceTokenConfig),
    Given(Arc<dyn ServiceCredentials>),
}

impl ServiceCredentialsPlugin {
    pub fn tokens(config: ServiceTokenConfig) -> Self {
        Self {
            source: Source::Tokens(config),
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
            Source::Tokens(_) => vec![PortId::of::<dyn Credentials>()],
            Source::Given(_) => Vec::new(),
        }
    }

    async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
        let provider: Arc<dyn ServiceCredentials> = match &self.source {
            Source::Tokens(config) => {
                Arc::new(config.resolve(&*ctx.get::<dyn Credentials>()).await?)
            }
            Source::Given(provider) => Arc::clone(provider),
        };
        ctx.provide(provider);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use karaka_credentials::EnvCredentials;
    use karaka_jws::pem;

    use super::*;

    fn key() -> (String, String) {
        let der = SigningKey::generate_pkcs8().unwrap();
        let public = SigningKey::from_pkcs8_der(&der).unwrap().public_key_pem();
        (pem("PRIVATE KEY", &der), public)
    }

    fn lookup(values: Vec<(&'static str, String)>) -> EnvCredentials {
        EnvCredentials::with_lookup(Arc::new(move |name| {
            values
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| value.clone())
        }))
    }

    #[tokio::test]
    async fn the_keys_are_read_by_reference_and_inline() {
        let (karaka_private, karaka_public) = key();
        let (app_private, app_public) = key();
        let (_, other_public) = key();
        let config = ServiceTokenConfig {
            karaka_id: Some("local".into()),
            signing: Some(SigningKeyConfig {
                kid: "karaka-1".into(),
                credential: CredentialRef::new("KARAKA_SIGNING").unwrap(),
            }),
            applications: vec![(
                "app".into(),
                vec![
                    PublicKeyConfig {
                        kid: "app-1".into(),
                        source: PublicKeySource::Credential(CredentialRef::new("APP_KEY").unwrap()),
                    },
                    PublicKeyConfig {
                        kid: "app-2".into(),
                        source: PublicKeySource::Inline(other_public),
                    },
                ],
            )],
        };
        // Escaped newlines, as a one-line environment variable has them.
        let credentials = lookup(vec![
            ("KARAKA_SIGNING", karaka_private.replace('\n', "\\n")),
            ("APP_KEY", app_public),
        ]);
        let tokens = config.resolve(&credentials).await.unwrap();

        // Karaka signs usage; the application verifies it with Karaka's key.
        let usage = tokens.sign("app", Purpose::Usage, None).unwrap();
        let app_side = Verifier::new(
            Party::Karaka("local".into()),
            Party::App("app".into()),
            Keys::new([("karaka-1", karaka_public.as_str())]).unwrap(),
        );
        app_side
            .verify(&usage, Purpose::Usage, ServiceTokens::now())
            .unwrap();
        assert_ne!(tokens.sign("app", Purpose::Usage, None).unwrap(), usage);
        assert!(tokens.sign("app", Purpose::AssessmentWork, None).is_err());

        // The application signs assessment work; Karaka verifies it once.
        let app = Signer::new("app-1", SigningKey::from_pkcs8_pem(&app_private).unwrap());
        let work = app
            .sign(
                &Party::App("app".into()),
                &Party::Karaka("local".into()),
                Purpose::AssessmentWork,
                None,
                ServiceTokens::now(),
            )
            .unwrap();
        tokens
            .verify(&work, "app", Purpose::AssessmentWork)
            .unwrap();
        assert_eq!(
            tokens.verify(&work, "app", Purpose::AssessmentWork),
            Err(Refusal::Replayed)
        );
        assert_eq!(
            tokens.verify(&work, "app", Purpose::DelegatedAccess),
            Err(Refusal::Audience)
        );
        assert_eq!(
            tokens.verify(&work, "elsewhere", Purpose::AssessmentWork),
            Err(Refusal::Key)
        );
        assert_eq!(
            tokens.verify("", "elsewhere", Purpose::AssessmentWork),
            Err(Refusal::Missing)
        );
    }

    #[tokio::test]
    async fn missing_and_bad_keys_are_refused_without_quoting_them() {
        let config = ServiceTokenConfig {
            karaka_id: Some("local".into()),
            signing: Some(SigningKeyConfig {
                kid: "karaka-1".into(),
                credential: CredentialRef::new("KARAKA_SIGNING").unwrap(),
            }),
            applications: Vec::new(),
        };
        assert_eq!(
            config.resolve(&lookup(Vec::new())).await.unwrap_err(),
            "server-auth: signing key credential \"KARAKA_SIGNING\" is not configured"
        );
        let error = config
            .resolve(&lookup(vec![("KARAKA_SIGNING", "secret-ish".into())]))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "server-auth: signing key credential \"KARAKA_SIGNING\": \"pkcs8\" must be PKCS#8 formatted string"
        );
        let config = ServiceTokenConfig {
            karaka_id: Some("local".into()),
            signing: None,
            applications: vec![(
                "app".into(),
                vec![PublicKeyConfig {
                    kid: "app-1".into(),
                    source: PublicKeySource::Credential(CredentialRef::new("APP_KEY").unwrap()),
                }],
            )],
        };
        assert_eq!(
            config.resolve(&lookup(Vec::new())).await.unwrap_err(),
            "server-auth: application \"app\" public key credential \"APP_KEY\" is not configured"
        );
        // Without a signing key, nothing is signed.
        let tokens = ServiceTokenConfig::default()
            .resolve(&lookup(Vec::new()))
            .await
            .unwrap();
        assert_eq!(
            tokens.sign("app", Purpose::Usage, None).unwrap_err(),
            "server-auth: no signing key is configured to sign usage tokens with"
        );
        assert!(
            ServiceTokens::new(None, None, vec![("app".into(), Keys::default())])
                .unwrap_err()
                .contains("\"karakaId\"")
        );
    }
}
