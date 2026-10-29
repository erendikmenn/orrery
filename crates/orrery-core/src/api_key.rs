//! API key format (`docs/contracts/data-model.md` section 12).
//!
//! A key is `<prefix>_<secret>`: the prefix is `orr_` plus 12 lowercase
//! base32 characters (`[a-z2-7]`), stored for lookup and display; the
//! secret is 32 random bytes, base64url-encoded without padding, of which
//! only a SHA-256 hash is stored.
//!
//! **Why a single SHA-256.** The secret is 256 bits from the operating
//! system's random number generator, so its hash cannot be reversed or
//! brute-forced, and a slow password hash (Argon2, bcrypt, scrypt) would
//! only add tens of milliseconds to every authenticated request without
//! adding security: those exist to protect low-entropy, human-chosen
//! passwords. For the same reason a server-side pepper adds nothing. The
//! hash comparison runs in constant time ([`ApiKey::verify`]), and the
//! prefix (60 random bits) is public: it only selects the row to compare
//! against.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use crate::error::{ErrorCode, HasErrorCode};
use crate::secret::{SecretBytes, SecretString};

/// Length of the prefix (`orr_` and 12 base32 characters).
pub const PREFIX_LEN: usize = 16;
/// Length of the secret in bytes.
pub const SECRET_LEN: usize = 32;
/// Length of the stored SHA-256 hash of the secret.
pub const SECRET_HASH_LEN: usize = 32;

/// Lowercase RFC 4648 base32 alphabet of the prefix.
const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// Number of random characters after `orr_`.
const PREFIX_RANDOM_CHARS: usize = PREFIX_LEN - 4;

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

/// The operating system's random number generator failed, so no key could
/// be generated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the system random number generator failed")]
pub struct RandomUnavailable;

impl HasErrorCode for RandomUnavailable {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Internal
    }
}

impl ApiKey {
    /// A new key: a random prefix (60 bits) and a random 32-byte secret,
    /// both from the operating system's random number generator.
    pub fn generate() -> Result<Self, RandomUnavailable> {
        let mut choices = [0_u8; PREFIX_RANDOM_CHARS];
        getrandom::fill(&mut choices).map_err(|_| RandomUnavailable)?;
        let mut prefix = String::with_capacity(PREFIX_LEN);
        prefix.push_str("orr_");
        // 256 is a multiple of 32, so the low five bits are uniform.
        prefix.extend(
            choices
                .iter()
                .filter_map(|b| BASE32.get(usize::from(b & 31)).copied().map(char::from)),
        );
        let mut secret = vec![0_u8; SECRET_LEN];
        let filled = getrandom::fill(&mut secret);
        let secret = SecretBytes::new(secret);
        filled.map_err(|_| RandomUnavailable)?;
        Ok(Self { prefix, secret })
    }

    /// Parses `orr_<12 x [a-z2-7]>_<base64url of 32 bytes>`.
    pub fn parse(key: &SecretString) -> Result<Self, InvalidApiKey> {
        Self::parse_str(key.expose())
    }

    /// Parses a key from a borrowed string (a request header). The caller
    /// must not log `text`.
    pub fn parse_str(text: &str) -> Result<Self, InvalidApiKey> {
        let (prefix, secret) = text.split_at_checked(PREFIX_LEN).ok_or(InvalidApiKey)?;
        let id = prefix.strip_prefix("orr_").ok_or(InvalidApiKey)?;
        if !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        {
            return Err(InvalidApiKey);
        }
        let encoded = secret.strip_prefix('_').ok_or(InvalidApiKey)?;
        let bytes = SecretBytes::new(URL_SAFE_NO_PAD.decode(encoded).map_err(|_| InvalidApiKey)?);
        if bytes.expose().len() != SECRET_LEN {
            return Err(InvalidApiKey);
        }
        Ok(Self {
            prefix: prefix.to_owned(),
            secret: bytes,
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

    /// The full key (`<prefix>_<secret>`), to show once when it is
    /// created. Never log it.
    pub fn to_key_string(&self) -> SecretString {
        let mut text = String::with_capacity(PREFIX_LEN + 1 + 43);
        text.push_str(&self.prefix);
        text.push('_');
        URL_SAFE_NO_PAD.encode_string(self.secret.expose(), &mut text);
        SecretString::new(text)
    }

    /// The SHA-256 hash of the secret: the only form of it that is stored.
    pub fn secret_sha256(&self) -> [u8; SECRET_HASH_LEN] {
        Sha256::digest(self.secret.expose()).into()
    }

    /// Whether `stored_hash` is the SHA-256 hash of this key's secret. The
    /// comparison takes the same time whichever byte differs.
    pub fn verify(&self, stored_hash: &[u8]) -> bool {
        self.secret_sha256().ct_eq(stored_hash).into()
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

    #[test]
    fn generated_keys_parse_back_and_differ() {
        let first = ApiKey::generate().unwrap();
        let second = ApiKey::generate().unwrap();
        assert_ne!(first.prefix(), second.prefix());
        assert_ne!(first.secret(), second.secret());
        for generated in [&first, &second] {
            let text = generated.to_key_string();
            assert_eq!(text.expose().len(), PREFIX_LEN + 1 + 43);
            let parsed = ApiKey::parse(&text).unwrap();
            assert_eq!(parsed.prefix(), generated.prefix());
            assert_eq!(parsed.secret(), generated.secret());
            assert!(
                !format!("{generated:?}").contains(text.expose().get(PREFIX_LEN + 1..).unwrap())
            );
        }
    }

    #[test]
    fn generated_prefixes_use_the_whole_alphabet() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let key = ApiKey::generate().unwrap();
            seen.extend(key.prefix().get(4..).unwrap().chars());
        }
        assert_eq!(seen.len(), 32, "{seen:?}");
    }

    #[test]
    fn verification_needs_the_hash_of_the_same_secret() {
        let secret = URL_SAFE_NO_PAD.encode([7_u8; 32]);
        let parsed = ApiKey::parse(&key(&format!("orr_abcdefgh2345_{secret}"))).unwrap();
        // SHA-256 of 32 bytes of 0x07.
        let expected = Sha256::digest([7_u8; 32]);
        assert_eq!(parsed.secret_sha256().as_slice(), expected.as_slice());
        assert!(parsed.verify(expected.as_slice()));

        let mut wrong = parsed.secret_sha256();
        wrong[31] ^= 1;
        assert!(!parsed.verify(&wrong));
        assert!(!parsed.verify(&parsed.secret_sha256()[..31]));
        assert!(!parsed.verify(&[]));

        let other = ApiKey::parse(&key(&format!(
            "orr_abcdefgh2345_{}",
            URL_SAFE_NO_PAD.encode([8_u8; 32])
        )))
        .unwrap();
        assert!(!other.verify(expected.as_slice()));
        assert_eq!(RandomUnavailable.error_code(), ErrorCode::Internal);
    }
}
