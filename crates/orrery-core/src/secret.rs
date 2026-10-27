//! Secret values.
//!
//! API keys, tokens, passwords and keys are wrapped in [`Secret`], whose
//! `Debug` and `Display` print `[redacted]`, so a secret cannot reach a log
//! line, an error message or a panic message by formatting. The value is
//! zeroed when dropped. Reading it requires an explicit
//! [`Secret::expose`].

use std::fmt;

use zeroize::{Zeroize, ZeroizeOnDrop};

/// The text printed instead of a secret.
pub const REDACTED: &str = "[redacted]";

/// A secret value.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct Secret<T: Zeroize>(T);

impl<T: Zeroize> Secret<T> {
    /// Wraps a secret value.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The secret value. Never format or log it.
    pub const fn expose(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T: Zeroize> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T: Zeroize> From<T> for Secret<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

/// A secret string (passwords, API keys, tokens).
pub type SecretString = Secret<String>;

/// Secret bytes (encryption and signing keys).
pub type SecretBytes = Secret<Vec<u8>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    #[allow(dead_code)]
    struct Config {
        password: SecretString,
    }

    #[test]
    fn formatting_never_shows_the_value() {
        let secret = SecretString::new("hunter2".to_owned());
        assert_eq!(format!("{secret}"), REDACTED);
        assert_eq!(format!("{secret:?}"), REDACTED);
        assert_eq!(format!("{:?}", Some(&secret)), "Some([redacted])");
        assert_eq!(secret.expose(), "hunter2");
        let config = Config {
            password: "hunter2".to_owned().into(),
        };
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn zeroizes_on_request() {
        let mut secret = SecretBytes::new(vec![1, 2, 3]);
        secret.zeroize();
        assert!(secret.expose().is_empty());
        assert_eq!(SecretBytes::new(vec![1]), SecretBytes::new(vec![1]));
    }
}
