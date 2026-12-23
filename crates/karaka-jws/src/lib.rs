//! The JWS pieces Karaka's token checks share, so the browser credentials
//! (`karaka-browser-auth`) and the service tokens (`karaka-server-auth`)
//! read keys and base64 one way: base64 in both alphabets, SPKI PEM public
//! keys as jose's `importSPKI` reads them, and PKCS #8 PEM ES256 signing
//! keys as jose's `importPKCS8` does. It also makes the random v4 ids
//! every Karaka crate uses (`karaka-session` re-exports them), service
//! tokens' `jti`s among them.
//!
//! The claim checks stay with each token: jose's for browser credentials,
//! the service-token contract's (`docs/service-tokens.md`) for those.

mod base64;
mod signing;
mod spki;
mod uuid;

pub use base64::{decode_canonical, decode_standard, decode_url, encode_standard, encode_url};
pub use signing::{SigningKey, pem, random_bytes};
pub use spki::{Algorithm, PublicKey, import};
pub use uuid::{random_uuid, try_random_uuid};
