//! Identity attribute redaction (`docs/contracts/data-model.md` section
//! 4.4, ADR 0034).
//!
//! OTLP ingest removes a small exact-key set of identity attributes before
//! mapping. The default set and the keys a policy may never drop
//! (routing, identity, experiment links, model, provider and usage) are
//! data, shared with the oracle:
//! `docs/contracts/identity-attributes-v1.json`. A workspace's policy
//! subtracts `keep_keys` and adds `drop_keys`.

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, LazyLock};

use serde::Deserialize;

use crate::error::ValidationError;

/// The most keys a policy's `drop_keys` may hold.
pub const MAX_DROP_KEYS: usize = 64;
/// The longest key a policy may name, in bytes.
pub const MAX_KEY_BYTES: usize = 128;

#[derive(Deserialize)]
struct IdentityAttributes {
    default_redacted: Vec<String>,
    reserved: Vec<String>,
}

static IDENTITY_ATTRIBUTES: LazyLock<IdentityAttributes> = LazyLock::new(|| {
    #[allow(clippy::expect_used)] // Compiled in and parsed by a unit test.
    serde_json::from_str(include_str!(
        "../../../docs/contracts/identity-attributes-v1.json"
    ))
    .expect("identity-attributes-v1.json is valid")
});

/// The keys removed unless a policy keeps them.
pub fn default_redacted() -> &'static [String] {
    &IDENTITY_ATTRIBUTES.default_redacted
}

/// The keys no policy may drop: they carry project routing, identity,
/// experiment links, model, provider and usage.
pub fn reserved() -> &'static [String] {
    &IDENTITY_ATTRIBUTES.reserved
}

/// The keys of a redaction, by exact match on the whole key.
pub type KeySet = Arc<HashSet<String>>;

/// A workspace's adjustment of the default set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionPolicy {
    /// Default keys this workspace keeps.
    pub keep_keys: Vec<String>,
    /// Keys this workspace removes on top of the defaults.
    pub drop_keys: Vec<String>,
}

impl RedactionPolicy {
    /// A checked policy: `keep_keys` may name only default keys;
    /// `drop_keys` holds at most [`MAX_DROP_KEYS`] keys of at most
    /// [`MAX_KEY_BYTES`] bytes and names no [`reserved`] key. Keys are
    /// deduplicated and sorted.
    pub fn new(keep_keys: Vec<String>, drop_keys: Vec<String>) -> Result<Self, ValidationError> {
        let defaults: HashSet<&str> = default_redacted().iter().map(String::as_str).collect();
        if keep_keys.iter().any(|key| !defaults.contains(key.as_str())) {
            return Err(ValidationError::new(
                "keep_keys",
                "may name only keys of the default redacted set",
            ));
        }
        let reserved: HashSet<&str> = reserved().iter().map(String::as_str).collect();
        let keep_keys: BTreeSet<String> = keep_keys.into_iter().collect();
        let drop_keys: BTreeSet<String> = drop_keys.into_iter().collect();
        if drop_keys.len() > MAX_DROP_KEYS {
            return Err(ValidationError::new("drop_keys", "holds too many keys"));
        }
        if drop_keys
            .iter()
            .any(|key| key.is_empty() || key.len() > MAX_KEY_BYTES)
        {
            return Err(ValidationError::new(
                "drop_keys",
                "keys must hold 1 to 128 bytes",
            ));
        }
        if drop_keys.iter().any(|key| reserved.contains(key.as_str())) {
            return Err(ValidationError::new(
                "drop_keys",
                "may not name a reserved attribute",
            ));
        }
        Ok(Self {
            keep_keys: keep_keys.into_iter().collect(),
            drop_keys: drop_keys.into_iter().collect(),
        })
    }

    /// The keys this policy removes: the defaults, minus `keep_keys`, plus
    /// `drop_keys`.
    pub fn effective(&self) -> KeySet {
        let mut keys: HashSet<String> = default_redacted()
            .iter()
            .filter(|key| !self.keep_keys.contains(key))
            .cloned()
            .collect();
        keys.extend(self.drop_keys.iter().cloned());
        Arc::new(keys)
    }

    /// The set when the metadata store cannot be read: this policy
    /// without its `keep_keys`, so it never removes less.
    pub fn effective_without_keeps(&self) -> KeySet {
        Self {
            keep_keys: Vec::new(),
            drop_keys: self.drop_keys.clone(),
        }
        .effective()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_file_parses_and_its_lists_are_disjoint() {
        assert!(!default_redacted().is_empty());
        assert!(!reserved().is_empty());
        let reserved: HashSet<&String> = reserved().iter().collect();
        for key in default_redacted() {
            assert!(!reserved.contains(key), "{key}");
        }
    }

    #[test]
    fn a_policy_adjusts_the_default_set() {
        assert!(
            RedactionPolicy::default()
                .effective()
                .contains("user.email")
        );
        let policy = RedactionPolicy::new(
            vec!["user.email".to_owned()],
            vec!["user.id".to_owned(), "user.id".to_owned()],
        )
        .unwrap();
        assert_eq!(policy.drop_keys, ["user.id"]);
        let set = policy.effective();
        assert!(!set.contains("user.email"));
        assert!(set.contains("user.id"));
        assert!(set.contains("user.name"));
        let fallback = policy.effective_without_keeps();
        assert!(fallback.contains("user.email"));
        assert!(fallback.contains("user.id"));
    }

    #[test]
    fn invalid_policies_are_refused() {
        // Not a default key.
        assert_eq!(
            RedactionPolicy::new(vec!["user.id".to_owned()], Vec::new())
                .unwrap_err()
                .field,
            "keep_keys"
        );
        // Reserved, empty, too long, too many.
        for bad in [
            vec!["gen_ai.request.model".to_owned()],
            vec![String::new()],
            vec!["x".repeat(MAX_KEY_BYTES + 1)],
            (0..=MAX_DROP_KEYS).map(|i| format!("k{i}")).collect(),
        ] {
            assert_eq!(
                RedactionPolicy::new(Vec::new(), bad.clone())
                    .unwrap_err()
                    .field,
                "drop_keys",
                "{bad:?}"
            );
        }
        assert!(RedactionPolicy::new(Vec::new(), vec!["x".repeat(MAX_KEY_BYTES)]).is_ok());
    }
}
