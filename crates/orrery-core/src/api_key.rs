//! API key format (`docs/contracts/data-model.md` section 12).
//!
//! A key is `<prefix>_<secret>`: the prefix is `orr_` plus 12 lowercase
//! base32 characters (`[a-z2-7]`), stored for lookup and display; the
//! secret is 32 random bytes, base64url-encoded without padding, of which
//! only a SHA-256 hash is stored.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::error::{ErrorCode, HasErrorCode};
use crate::secret::{SecretBytes, SecretString};

/// Length of the prefix (`orr_` and 12 base32 characters).
pub const PREFIX_LEN: usize = 16;
/// Length of the secret in bytes.
pub const SECRET_LEN: usize = 32;

/// A parsed API key.
#[derive(Clone)]
pub struct ApiKey {
    prefix: String,
    secret: SecretBytes,
}

/// A string that is not an orrery API key. Never carries the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an orrery API key (orr_<12 base32 characters>_<base64url secret>)")]
pub struct InvalidApiKey;

impl HasErrorCode for InvalidApiKey {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Unauthorized
    }
}

impl ApiKey {
    /// Parses `orr_<12 x [a-z2-7]>_<base64url of 32 bytes>`.
    pub fn parse(key: &SecretString) -> Result<Self, InvalidApiKey> {
        let text = key.expose();
        let (prefix, secret) = text.split_at_checked(PREFIX_LEN).ok_or(InvalidApiKey)?;
        let id = prefix.strip_prefix("orr_").ok_or(InvalidApiKey)?;
        if !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        {
            return Err(InvalidApiKey);
        }
        let encoded = secret.strip_prefix('_').ok_or(InvalidApiKey)?;
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| InvalidApiKey)?;
        if bytes.len() != SECRET_LEN {
            return Err(InvalidApiKey);
        }
        Ok(Self {
            prefix: prefix.to_owned(),
            secret: SecretBytes::new(bytes),
        })
    }

    /// The public prefix (`orr_` and 12 base32 characters).
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The 32 secret bytes. Never log them.
    pub fn secret(&self) -> &SecretBytes {
        &self.secret
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKey")
            .field("prefix", &self.prefix)
            .field("secret", &self.secret)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> SecretString {
        SecretString::new(text.to_owned())
    }

    #[test]
    fn parses_valid_keys() {
        let secret = URL_SAFE_NO_PAD.encode([7_u8; 32]);
        let parsed = ApiKey::parse(&key(&format!("orr_abcdefgh2345_{secret}"))).unwrap();
        assert_eq!(parsed.prefix(), "orr_abcdefgh2345");
        assert_eq!(parsed.secret().expose(), &vec![7_u8; 32]);
        assert!(!format!("{parsed:?}").contains(&secret));
    }

    #[test]
    fn rejects_everything_else() {
        let secret = URL_SAFE_NO_PAD.encode([7_u8; 32]);
        let short = URL_SAFE_NO_PAD.encode([7_u8; 16]);
        for text in [
            String::new(),
            "orr_".to_owned(),
            format!("orr_ABCDEFGH2345_{secret}"),
            format!("orr_abcdefgh2341_{secret}"),
            format!("orr_abcdefgh234_{secret}"),
            format!("orx_abcdefgh2345_{secret}"),
            format!("orr_abcdefgh2345-{secret}"),
            format!("orr_abcdefgh2345_{short}"),
            format!("orr_abcdefgh2345_{secret}="),
            "orr_abcdéfgh2345_x".to_owned(),
        ] {
            assert_eq!(
                ApiKey::parse(&key(&text)).err(),
                Some(InvalidApiKey),
                "{text}"
            );
        }
        assert_eq!(InvalidApiKey.error_code(), ErrorCode::Unauthorized);
    }
}
