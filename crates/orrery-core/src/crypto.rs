//! BYOK envelope encryption (`docs/architecture.md` section 8, ADR 0007).
//!
//! A provider credential's secret is encrypted with its workspace's data
//! key (DEK), and the DEK is wrapped by a [`KeyWrapper`]: the master key
//! from `ORRERY_MASTER_KEY` locally ([`LocalKeyWrapper`]), KMS later. Both
//! layers are AES-256-GCM (`RustCrypto`'s `aes-gcm`, key schedules zeroized on
//! drop) with a random 96-bit nonce and associated data that binds the
//! ciphertext to its place:
//!
//! - a DEK: `orrery/dek/v1 ‖ workspace_id` ([`dek_aad`]);
//! - a secret: `orrery/provider-credential/v1 ‖ workspace_id ‖
//!   credential_id` ([`credential_aad`]),
//!
//! (ids as their 16 bytes), so a ciphertext moved to another row or
//! workspace fails to decrypt. Keys and plaintexts live in zeroized
//! buffers; nothing here formats a key or a plaintext.

use std::fmt;

use aes_gcm::aead::{Aead as _, KeyInit as _, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::ids::{CredentialId, WorkspaceId};
use crate::secret::SecretString;

/// Length of every key (AES-256).
pub const KEY_LEN: usize = 32;
/// Length of every nonce.
pub const NONCE_LEN: usize = 12;
/// Length of the authentication tag that ends every ciphertext.
pub const TAG_LEN: usize = 16;

/// The associated-data tag of wrapped DEKs.
const DEK_TAG: &[u8] = b"orrery/dek/v1";
/// The associated-data tag of credential secrets.
const CREDENTIAL_TAG: &[u8] = b"orrery/provider-credential/v1";
/// What a local master key's id is derived from.
const MASTER_KEY_ID_TAG: &[u8] = b"orrery/master-key-id/v1";

/// Why encryption or decryption failed. Never carries key material or
/// plaintext.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// The system random number generator failed.
    #[error("the system random number generator failed")]
    RandomUnavailable,
    /// Authentication failed: a wrong key, wrong associated data (a
    /// ciphertext moved to another row or workspace) or a tampered
    /// ciphertext.
    #[error("decryption failed")]
    Decrypt,
    /// A key that is not 32 bytes, or a nonce that is not 12.
    #[error("invalid key material")]
    InvalidKey,
    /// A DEK wrapped by a master key this process does not have.
    #[error("the data key was wrapped by master key {0}, which is not configured")]
    UnknownMasterKey(String),
    /// A decrypted secret that is not UTF-8.
    #[error("a decrypted secret is not text")]
    NotText,
}

/// An AES-256-GCM ciphertext (tag included) and its nonce.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    /// The random nonce.
    pub nonce: [u8; NONCE_LEN],
    /// The ciphertext, ending with the 16-byte tag.
    pub ciphertext: Vec<u8>,
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sealed")
            .field("ciphertext_len", &self.ciphertext.len())
            .finish_non_exhaustive()
    }
}

fn random<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes).map_err(|_| CryptoError::RandomUnavailable)?;
    Ok(bytes)
}

fn cipher(key: &[u8; KEY_LEN]) -> Result<Aes256Gcm, CryptoError> {
    Aes256Gcm::new_from_slice(key).map_err(|_| CryptoError::InvalidKey)
}

/// Encrypts `plaintext` under `key` with `aad` and a fresh random nonce.
pub fn seal(key: &[u8; KEY_LEN], plaintext: &[u8], aad: &[u8]) -> Result<Sealed, CryptoError> {
    let nonce = random::<NONCE_LEN>()?;
    let ciphertext = cipher(key)?
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::Decrypt)?;
    Ok(Sealed { nonce, ciphertext })
}

/// Decrypts `sealed` under `key` with `aad`, into a zeroized buffer.
pub fn open(
    key: &[u8; KEY_LEN],
    sealed: &Sealed,
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    cipher(key)?
        .decrypt(
            &Nonce::from(sealed.nonce),
            Payload {
                msg: &sealed.ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Decrypt)
}

/// The associated data of `workspace`'s wrapped DEK:
/// `orrery/dek/v1 ‖ workspace_id`.
pub fn dek_aad(workspace: WorkspaceId) -> Vec<u8> {
    let mut aad = DEK_TAG.to_vec();
    aad.extend_from_slice(workspace.as_bytes());
    aad
}

/// The associated data of a credential's secret:
/// `orrery/provider-credential/v1 ‖ workspace_id ‖ credential_id`.
pub fn credential_aad(workspace: WorkspaceId, credential: CredentialId) -> Vec<u8> {
    let mut aad = CREDENTIAL_TAG.to_vec();
    aad.extend_from_slice(workspace.as_bytes());
    aad.extend_from_slice(credential.as_bytes());
    aad
}

/// A workspace's data-encryption key (32 random bytes, zeroized on drop).
pub struct DataKey(Zeroizing<[u8; KEY_LEN]>);

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DataKey([redacted])")
    }
}

impl DataKey {
    /// A fresh random key.
    pub fn generate() -> Result<Self, CryptoError> {
        Ok(Self(Zeroizing::new(random::<KEY_LEN>()?)))
    }

    /// A key from its 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let array: [u8; KEY_LEN] = bytes.try_into().map_err(|_| CryptoError::InvalidKey)?;
        Ok(Self(Zeroizing::new(array)))
    }

    /// Encrypts credential `credential`'s secret of `workspace`.
    pub fn seal_secret(
        &self,
        workspace: WorkspaceId,
        credential: CredentialId,
        secret: &SecretString,
    ) -> Result<Sealed, CryptoError> {
        seal(
            &self.0,
            secret.expose().as_bytes(),
            &credential_aad(workspace, credential),
        )
    }

    /// Decrypts credential `credential`'s secret of `workspace`.
    pub fn open_secret(
        &self,
        workspace: WorkspaceId,
        credential: CredentialId,
        sealed: &Sealed,
    ) -> Result<SecretString, CryptoError> {
        let plaintext = open(&self.0, sealed, &credential_aad(workspace, credential))?;
        let text = std::str::from_utf8(&plaintext).map_err(|_| CryptoError::NotText)?;
        Ok(SecretString::new(text.to_owned()))
    }
}

/// A DEK as stored (`workspace_keys`): which master key wrapped it, and
/// its sealed bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrappedKey {
    /// The id of the master key (or KMS key) that wrapped it.
    pub key_id: String,
    /// The sealed DEK (48 bytes: 32 and the tag).
    pub sealed: Sealed,
}

/// The wrapping of workspace data keys: the local master key now, KMS
/// later (`docs/architecture.md` section 8).
#[async_trait::async_trait]
pub trait KeyWrapper: Send + Sync + fmt::Debug {
    /// The id new wraps are made under.
    fn current_key_id(&self) -> &str;

    /// Wraps `dek` of `workspace` under the current key.
    async fn wrap(&self, workspace: WorkspaceId, dek: &DataKey) -> Result<WrappedKey, CryptoError>;

    /// Unwraps a DEK of `workspace` under the key it names.
    async fn unwrap(
        &self,
        workspace: WorkspaceId,
        wrapped: &WrappedKey,
    ) -> Result<DataKey, CryptoError>;
}

/// A local master key and its id.
pub struct MasterKey {
    id: String,
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl MasterKey {
    /// The master key of these 32 bytes. Its id is `local-` and the first
    /// 16 hex digits of `SHA-256("orrery/master-key-id/v1" ‖ key)`: the
    /// same key always has the same id, and the id reveals nothing about
    /// the key.
    pub fn new(bytes: &[u8]) -> Result<Self, CryptoError> {
        let key: [u8; KEY_LEN] = bytes.try_into().map_err(|_| CryptoError::InvalidKey)?;
        let mut hasher = Sha256::new();
        hasher.update(MASTER_KEY_ID_TAG);
        hasher.update(key);
        let digest = hasher.finalize();
        let id = digest
            .iter()
            .take(8)
            .fold(String::from("local-"), |mut id, byte| {
                let _ = std::fmt::Write::write_fmt(&mut id, format_args!("{byte:02x}"));
                id
            });
        Ok(Self {
            id,
            key: Zeroizing::new(key),
        })
    }

    /// The key's id.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Wraps DEKs with the local master key (`ORRERY_MASTER_KEY`), and
/// unwraps those of previous master keys too
/// (`ORRERY_PREVIOUS_MASTER_KEYS`), so a rotation can rewrap them.
#[derive(Debug)]
pub struct LocalKeyWrapper {
    current: MasterKey,
    previous: Vec<MasterKey>,
}

impl LocalKeyWrapper {
    /// A wrapper with `current` and older `previous` keys.
    pub fn new(current: MasterKey, previous: Vec<MasterKey>) -> Self {
        Self { current, previous }
    }

    fn key(&self, id: &str) -> Option<&MasterKey> {
        std::iter::once(&self.current)
            .chain(&self.previous)
            .find(|key| key.id == id)
    }
}

#[async_trait::async_trait]
impl KeyWrapper for LocalKeyWrapper {
    fn current_key_id(&self) -> &str {
        &self.current.id
    }

    async fn wrap(&self, workspace: WorkspaceId, dek: &DataKey) -> Result<WrappedKey, CryptoError> {
        Ok(WrappedKey {
            key_id: self.current.id.clone(),
            sealed: seal(&self.current.key, dek.0.as_slice(), &dek_aad(workspace))?,
        })
    }

    async fn unwrap(
        &self,
        workspace: WorkspaceId,
        wrapped: &WrappedKey,
    ) -> Result<DataKey, CryptoError> {
        let key = self
            .key(&wrapped.key_id)
            .ok_or_else(|| CryptoError::UnknownMasterKey(wrapped.key_id.clone()))?;
        let bytes = open(&key.key, &wrapped.sealed, &dek_aad(workspace))?;
        DataKey::from_bytes(&bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapper(byte: u8) -> LocalKeyWrapper {
        LocalKeyWrapper::new(MasterKey::new(&[byte; 32]).unwrap(), Vec::new())
    }

    #[test]
    fn associated_data_is_the_tag_and_the_ids() {
        let workspace = WorkspaceId::new_v7();
        let credential = CredentialId::new_v7();
        let dek = dek_aad(workspace);
        assert_eq!(dek.get(..13).unwrap(), b"orrery/dek/v1");
        assert_eq!(dek.get(13..).unwrap(), workspace.as_bytes());
        let secret = credential_aad(workspace, credential);
        assert_eq!(secret.len(), 29 + 32);
        assert_eq!(secret.get(29..45).unwrap(), workspace.as_bytes());
        assert_eq!(secret.get(45..).unwrap(), credential.as_bytes());
    }

    #[tokio::test]
    async fn secrets_round_trip_only_in_their_place() {
        let keys = wrapper(1);
        let (workspace, credential) = (WorkspaceId::new_v7(), CredentialId::new_v7());
        let dek = DataKey::generate().unwrap();
        let wrapped = keys.wrap(workspace, &dek).await.unwrap();
        assert_eq!(wrapped.sealed.ciphertext.len(), KEY_LEN + TAG_LEN);
        assert_eq!(wrapped.key_id, keys.current_key_id());
        let secret = SecretString::new("sk-test-123".to_owned());
        let sealed = dek.seal_secret(workspace, credential, &secret).unwrap();
        assert!(!sealed.ciphertext.windows(11).any(|w| w == b"sk-test-123"));

        let dek = keys.unwrap(workspace, &wrapped).await.unwrap();
        assert_eq!(
            dek.open_secret(workspace, credential, &sealed)
                .unwrap()
                .expose(),
            "sk-test-123"
        );
        // Another credential, another workspace or a tampered ciphertext
        // does not decrypt.
        assert_eq!(
            dek.open_secret(workspace, CredentialId::new_v7(), &sealed)
                .err(),
            Some(CryptoError::Decrypt)
        );
        assert_eq!(
            dek.open_secret(WorkspaceId::new_v7(), credential, &sealed)
                .err(),
            Some(CryptoError::Decrypt)
        );
        let mut tampered = sealed.clone();
        tampered.ciphertext[0] ^= 1;
        assert!(dek.open_secret(workspace, credential, &tampered).is_err());
        // A DEK moved to another workspace does not unwrap.
        assert_eq!(
            keys.unwrap(WorkspaceId::new_v7(), &wrapped).await.err(),
            Some(CryptoError::Decrypt)
        );
        // Nonces are fresh: the same secret seals differently.
        let again = dek.seal_secret(workspace, credential, &secret).unwrap();
        assert_ne!(again.nonce, sealed.nonce);
        assert_ne!(again.ciphertext, sealed.ciphertext);
    }

    #[tokio::test]
    async fn rotation_unwraps_with_previous_keys_and_wraps_with_the_current() {
        let workspace = WorkspaceId::new_v7();
        let old = wrapper(1);
        let dek = DataKey::generate().unwrap();
        let wrapped = old.wrap(workspace, &dek).await.unwrap();
        // A process with only the new key cannot unwrap it...
        let new_only = wrapper(2);
        assert_eq!(
            new_only.unwrap(workspace, &wrapped).await.err(),
            Some(CryptoError::UnknownMasterKey(wrapped.key_id.clone()))
        );
        // ...one with the old key as a previous key can, and rewraps
        // under the new one.
        let rotating = LocalKeyWrapper::new(
            MasterKey::new(&[2; 32]).unwrap(),
            vec![MasterKey::new(&[1; 32]).unwrap()],
        );
        let unwrapped = rotating.unwrap(workspace, &wrapped).await.unwrap();
        let rewrapped = rotating.wrap(workspace, &unwrapped).await.unwrap();
        assert_eq!(rewrapped.key_id, new_only.current_key_id());
        assert!(new_only.unwrap(workspace, &rewrapped).await.is_ok());
    }

    #[test]
    fn key_ids_are_stable_and_reveal_nothing() {
        let a = MasterKey::new(&[7; 32]).unwrap();
        let b = MasterKey::new(&[7; 32]).unwrap();
        let c = MasterKey::new(&[8; 32]).unwrap();
        assert_eq!(a.id(), b.id());
        assert_ne!(a.id(), c.id());
        assert!(a.id().starts_with("local-"));
        assert_eq!(a.id().len(), 6 + 16);
        assert!(!format!("{a:?}").contains("0707"));
        assert!(MasterKey::new(&[1; 31]).is_err());
        assert_eq!(
            format!("{:?}", DataKey::generate().unwrap()),
            "DataKey([redacted])"
        );
    }

    #[test]
    fn sealed_values_print_only_the_ciphertext_length() {
        let sealed = seal(&[3; KEY_LEN], b"secret", b"aad").unwrap();
        assert_eq!(
            format!("{sealed:?}"),
            format!("Sealed {{ ciphertext_len: {}, .. }}", 6 + TAG_LEN)
        );
    }

    #[test]
    fn master_keys_print_only_their_id() {
        let key = MasterKey::new(&[7; KEY_LEN]).unwrap();
        assert_eq!(
            format!("{key:?}"),
            format!("MasterKey {{ id: {:?}, .. }}", key.id())
        );
    }
}
