//! ES256 signing keys, PKCS #8 PEM, as jose's `importPKCS8` reads them
//! for `ES256`.

use std::fmt;

use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

use crate::base64::decode_standard;

/// An ES256 private key, and the public key that goes with it.
pub struct SigningKey {
    pair: EcdsaKeyPair,
    random: SystemRandom,
}

// The private key is never printed.
impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey").finish_non_exhaustive()
    }
}

impl SigningKey {
    /// Imports a `PRIVATE KEY` PEM block holding a P-256 key.
    ///
    /// # Errors
    ///
    /// It isn't a PKCS #8 PEM, or not a P-256 key. The message never
    /// quotes the key.
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self, String> {
        let invalid = || "\"pkcs8\" must be PKCS#8 formatted string".to_owned();
        let pem = pem.trim();
        let body = pem
            .strip_prefix("-----BEGIN PRIVATE KEY-----")
            .and_then(|rest| rest.strip_suffix("-----END PRIVATE KEY-----"))
            .ok_or_else(invalid)?;
        let der = decode_standard(body).ok_or_else(invalid)?;
        Self::from_pkcs8_der(&der)
    }

    /// The same for the DER.
    ///
    /// # Errors
    ///
    /// Not a P-256 PKCS #8 key.
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, String> {
        let random = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &random)
            .map_err(|_| "Invalid key type for the given algorithm".to_owned())?;
        Ok(Self { pair, random })
    }

    /// A new key, as PKCS #8 DER: for test keys only.
    ///
    /// # Errors
    ///
    /// The system's random source failed.
    pub fn generate_pkcs8() -> Result<Vec<u8>, String> {
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .map(|document| document.as_ref().to_vec())
            .map_err(|_| "couldn't generate a key".to_owned())
    }

    /// The JWS signature of `message`: `r || s`, 64 bytes.
    ///
    /// # Errors
    ///
    /// The system's random source failed.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        self.pair
            .sign(&self.random, message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| "signing failed".to_owned())
    }

    /// The public key as an SPKI PEM block.
    pub fn public_key_pem(&self) -> String {
        // SubjectPublicKeyInfo for id-ecPublicKey over prime256v1, then the
        // 65-byte uncompressed point.
        const PREFIX: [u8; 26] = [
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        let mut der = PREFIX.to_vec();
        der.extend_from_slice(self.pair.public_key().as_ref());
        pem("PUBLIC KEY", &der)
    }
}

/// `count` random bytes from the system's source.
///
/// # Errors
///
/// The source failed.
pub fn random_bytes(count: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; count];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "the random source failed".to_owned())?;
    Ok(bytes)
}

/// A PEM block, 64 characters a line.
pub fn pem(label: &str, der: &[u8]) -> String {
    let body = crate::base64::encode_standard(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(line));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}
