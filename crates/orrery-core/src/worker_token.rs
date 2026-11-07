//! Worker token format (`docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md`).
//!
//! A worker token authenticates a fleet of eval workers to the worker API
//! (`/api/v1/worker/jobs/...`) and nowhere else. It is
//! `orrw_<12 base32 characters>_<secret>`, stored like an API key: the
//! public prefix for lookup and display, and the SHA-256 of its 32 random
//! secret bytes ([`crate::api_key`] explains why one SHA-256 suffices).

use std::fmt;

use crate::api_key::RandomUnavailable;
use crate::error::{ErrorCode, HasErrorCode};
use crate::prefixed::{self, Prefixed, SECRET_HASH_LEN};
use crate::secret::{SecretBytes, SecretString};

/// Length of the prefix (`orrw_` and 12 base32 characters).
pub const PREFIX_LEN: usize = 17;
/// The tag of worker tokens.
const TAG: &str = "orrw";

/// A parsed worker token.
#[derive(Clone)]
pub struct WorkerToken {
    prefix: String,
    secret: SecretBytes,
}

/// A string that is not a worker token. Never carries the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an orrery worker token (orrw_<12 base32 characters>_<base64url secret>)")]
pub struct InvalidWorkerToken;

impl HasErrorCode for InvalidWorkerToken {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Unauthorized
    }
}

impl WorkerToken {
    /// A new token: a random prefix (60 bits) and a random 32-byte secret.
    pub fn generate() -> Result<Self, RandomUnavailable> {
        let Prefixed { prefix, secret } = Prefixed::generate(TAG).map_err(|_| RandomUnavailable)?;
        Ok(Self { prefix, secret })
    }

    /// Parses `orrw_<12 x [a-z2-7]>_<base64url of 32 bytes>` from a
    /// borrowed string (a request header). The caller must not log `text`.
    pub fn parse_str(text: &str) -> Result<Self, InvalidWorkerToken> {
        let Prefixed { prefix, secret } = Prefixed::parse(TAG, text).ok_or(InvalidWorkerToken)?;
        Ok(Self { prefix, secret })
    }

    /// Whether `text` looks like a worker token (its tag), so a caller can
    /// tell it from an API key or a job key without parsing it.
    pub fn is_tagged(text: &str) -> bool {
        text.starts_with("orrw_")
    }

    /// The public prefix (`orrw_` and 12 base32 characters).
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The full token (`<prefix>_<secret>`), to show once. Never log it.
    pub fn to_token_string(&self) -> SecretString {
        Prefixed {
            prefix: self.prefix.clone(),
            secret: self.secret.clone(),
        }
        .to_text()
    }

    /// The SHA-256 hash of the secret: the only form of it that is stored.
    pub fn secret_sha256(&self) -> [u8; SECRET_HASH_LEN] {
        prefixed::sha256(self.secret.expose())
    }

    /// Whether `stored_hash` is the SHA-256 hash of this token's secret,
    /// compared in constant time.
    pub fn verify(&self, stored_hash: &[u8]) -> bool {
        prefixed::verify(self.secret.expose(), stored_hash)
    }
}

impl fmt::Debug for WorkerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerToken")
            .field("prefix", &self.prefix)
            .field("secret", &self.secret)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_and_never_print_their_secret() {
        let token = WorkerToken::generate().unwrap();
        assert!(token.prefix().starts_with("orrw_"));
        assert_eq!(token.prefix().len(), PREFIX_LEN);
        let text = token.to_token_string();
        assert!(WorkerToken::is_tagged(text.expose()));
        let parsed = WorkerToken::parse_str(text.expose()).unwrap();
        assert_eq!(parsed.prefix(), token.prefix());
        assert!(parsed.verify(&token.secret_sha256()));
        let secret = text.expose().get(PREFIX_LEN + 1..).unwrap();
        assert!(!format!("{token:?}").contains(secret));
        // API keys and job keys are not worker tokens.
        let key = crate::api_key::ApiKey::generate().unwrap().to_key_string();
        assert!(!WorkerToken::is_tagged(key.expose()));
        assert_eq!(
            WorkerToken::parse_str(key.expose()).err(),
            Some(InvalidWorkerToken)
        );
        assert!(WorkerToken::parse_str("orrw_").is_err());
        assert_eq!(InvalidWorkerToken.error_code(), ErrorCode::Unauthorized);
    }

    #[test]
    fn the_debug_form_names_the_prefix_and_hides_the_secret() {
        let token = WorkerToken::generate().unwrap();
        assert_eq!(
            format!("{token:?}"),
            format!(
                r#"WorkerToken {{ prefix: "{}", secret: [redacted] }}"#,
                token.prefix()
            )
        );
    }

    #[test]
    fn verification_needs_the_hash_of_the_same_secret() {
        let token = WorkerToken::generate().unwrap();
        let other = WorkerToken::generate().unwrap();
        assert!(token.verify(&token.secret_sha256()));
        assert!(!token.verify(&other.secret_sha256()));
        assert!(!token.verify(&[]));
    }
}
