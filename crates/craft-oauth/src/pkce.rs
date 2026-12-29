//! PKCE with the `S256` method (RFC 7636 section 4.2).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::error::Error;
use crate::secret::{CodeVerifier, random_token};

/// A new verifier: 32 random bytes, base64url-encoded without padding (RFC 7636 section 4.1).
pub(crate) fn new_verifier() -> Result<CodeVerifier, Error> {
    Ok(CodeVerifier::new(random_token()?))
}

/// The `S256` code challenge of a verifier: `BASE64URL(SHA256(ASCII(code_verifier)))`, without
/// padding (RFC 7636 section 4.2). An authorization server compares it with the verifier the token
/// request sends (section 4.6).
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}
