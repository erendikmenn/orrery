//! Prefixed bearer secrets: API keys (`orr_`) and worker tokens (`orrw_`).
//!
//! Both are `<tag>_<12 base32 characters>_<secret>`: the tag and the 12
//! random lowercase base32 characters (`[a-z2-7]`, 60 bits) form the public
//! prefix, stored for lookup and display; the secret is 32 random bytes,
//! base64url-encoded without padding, of which only a SHA-256 hash is
//! stored ([`crate::api_key`] explains why one SHA-256 suffices).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

use crate::secret::{SecretBytes, SecretString};

/// Length of the secret in bytes.
pub const SECRET_LEN: usize = 32;
/// Length of the stored SHA-256 hash of the secret.
pub const SECRET_HASH_LEN: usize = 32;
/// Random characters of a prefix after its tag.
pub const PREFIX_RANDOM_CHARS: usize = 12;

/// Lowercase RFC 4648 base32 alphabet of prefixes.
const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// The operating system's random number generator failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NoRandom;

/// A parsed or generated prefixed secret.
#[derive(Clone)]
pub(crate) struct Prefixed {
    pub prefix: String,
    pub secret: SecretBytes,
}

/// `n` random lowercase base32 characters.
pub(crate) fn random_base32(n: usize) -> Result<String, NoRandom> {
    let mut choices = vec![0_u8; n];
    getrandom::fill(&mut choices).map_err(|_| NoRandom)?;
    // 256 is a multiple of 32, so the low five bits are uniform.
    Ok(choices
        .iter()
        .filter_map(|b| BASE32.get(usize::from(b & 31)).copied().map(char::from))
        .collect())
}

/// `n` random bytes, held as a secret.
pub(crate) fn random_secret(n: usize) -> Result<SecretBytes, NoRandom> {
    let mut secret = vec![0_u8; n];
    let filled = getrandom::fill(&mut secret);
    let secret = SecretBytes::new(secret);
    filled.map_err(|_| NoRandom)?;
    Ok(secret)
}

impl Prefixed {
    /// A fresh secret with a random prefix after `tag` (`orr`, `orrw`).
    pub(crate) fn generate(tag: &str) -> Result<Self, NoRandom> {
        let mut prefix = String::with_capacity(tag.len() + 1 + PREFIX_RANDOM_CHARS);
        prefix.push_str(tag);
        prefix.push('_');
        prefix.push_str(&random_base32(PREFIX_RANDOM_CHARS)?);
        Ok(Self {
            prefix,
            secret: random_secret(SECRET_LEN)?,
        })
    }

    /// Parses `<tag>_<12 x [a-z2-7]>_<base64url of 32 bytes>`.
    pub(crate) fn parse(tag: &str, text: &str) -> Option<Self> {
        let prefix_len = tag.len() + 1 + PREFIX_RANDOM_CHARS;
        let (prefix, secret) = text.split_at_checked(prefix_len)?;
        let id = prefix.strip_prefix(tag)?.strip_prefix('_')?;
        if !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        {
            return None;
        }
        let encoded = secret.strip_prefix('_')?;
        let bytes = SecretBytes::new(URL_SAFE_NO_PAD.decode(encoded).ok()?);
        if bytes.expose().len() != SECRET_LEN {
            return None;
        }
        Some(Self {
            prefix: prefix.to_owned(),
            secret: bytes,
        })
    }

    /// The full text (`<prefix>_<secret>`). Never log it.
    pub(crate) fn to_text(&self) -> SecretString {
        let mut text = String::with_capacity(self.prefix.len() + 1 + 43);
        text.push_str(&self.prefix);
        text.push('_');
        URL_SAFE_NO_PAD.encode_string(self.secret.expose(), &mut text);
        SecretString::new(text)
    }
}

/// The SHA-256 hash of `secret`: the only form of it that is stored.
pub(crate) fn sha256(secret: &[u8]) -> [u8; SECRET_HASH_LEN] {
    Sha256::digest(secret).into()
}

/// Whether `stored_hash` is the SHA-256 hash of `secret`, compared in
/// constant time.
pub(crate) fn verify(secret: &[u8], stored_hash: &[u8]) -> bool {
    sha256(secret).ct_eq(stored_hash).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_select_the_format() {
        let token = Prefixed::generate("orrw").unwrap();
        assert!(token.prefix.starts_with("orrw_"));
        assert_eq!(token.prefix.len(), 17);
        let text = token.to_text();
        let parsed = Prefixed::parse("orrw", text.expose()).unwrap();
        assert_eq!(parsed.prefix, token.prefix);
        assert_eq!(parsed.secret, token.secret);
        // Another tag does not parse it.
        assert!(Prefixed::parse("orr", text.expose()).is_none());
        assert!(verify(
            token.secret.expose(),
            &sha256(token.secret.expose())
        ));
        assert!(!verify(token.secret.expose(), &[0; 32]));
    }
}
