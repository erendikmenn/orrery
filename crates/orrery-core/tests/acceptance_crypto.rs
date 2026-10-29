//! B-2 envelope-key size, identity and nonce substitution controls.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use orrery_core::crypto::{CryptoError, DataKey, KeyWrapper, LocalKeyWrapper, MasterKey};
use orrery_core::ids::{CredentialId, WorkspaceId};
use orrery_core::secret::SecretString;

#[test]
fn acceptance_master_key_size_and_domain_separated_identity() {
    for size in [0, 31, 33, 64] {
        assert_eq!(
            MasterKey::new(&vec![11; size]).unwrap_err(),
            CryptoError::InvalidKey
        );
    }
    let key = MasterKey::new(&[11; 32]).unwrap();
    // Fixed vectors calculated independently with Python hashlib.sha256.
    assert_eq!(key.id(), "local-b1b09972875ba4ef");
    assert_eq!(key.id(), MasterKey::new(&[11; 32]).unwrap().id());
    assert_ne!(key.id(), MasterKey::new(&[12; 32]).unwrap().id());
    assert_ne!(key.id(), "local-f0e38b830ebd8a50");
}

#[tokio::test]
async fn acceptance_wrapped_key_rejects_wrong_workspace_master_and_tampering() {
    let workspace = WorkspaceId::new_v7();
    let credential = CredentialId::new_v7();
    let keyring = LocalKeyWrapper::new(MasterKey::new(&[11; 32]).unwrap(), vec![]);
    let dek = DataKey::generate().unwrap();
    let wrapped = keyring.wrap(workspace, &dek).await.unwrap();
    assert_eq!(wrapped.sealed.ciphertext.len(), 48);
    assert_eq!(wrapped.sealed.nonce.len(), 12);
    assert_eq!(wrapped.key_id, keyring.current_key_id());
    let secret = SecretString::new("fake-envelope-canary".into());
    let sealed = dek.seal_secret(workspace, credential, &secret).unwrap();
    let restored = keyring.unwrap(workspace, &wrapped).await.unwrap();
    assert!(
        restored
            .open_secret(workspace, credential, &sealed)
            .unwrap()
            .expose()
            == secret.expose()
    );
    assert_eq!(
        keyring
            .unwrap(WorkspaceId::new_v7(), &wrapped)
            .await
            .unwrap_err(),
        CryptoError::Decrypt
    );
    let wrong = LocalKeyWrapper::new(MasterKey::new(&[12; 32]).unwrap(), vec![]);
    assert_eq!(
        wrong.unwrap(workspace, &wrapped).await.unwrap_err(),
        CryptoError::UnknownMasterKey(wrapped.key_id.clone())
    );
    for position in 0..48 {
        let mut corrupt = wrapped.clone();
        corrupt.sealed.ciphertext[position] ^= 1;
        assert_eq!(
            keyring.unwrap(workspace, &corrupt).await.unwrap_err(),
            CryptoError::Decrypt
        );
    }
    for position in 0..12 {
        let mut corrupt = wrapped.clone();
        corrupt.sealed.nonce[position] ^= 1;
        assert_eq!(
            keyring.unwrap(workspace, &corrupt).await.unwrap_err(),
            CryptoError::Decrypt
        );
    }
}

#[test]
fn acceptance_ciphertexts_need_their_original_nonce() {
    let dek = DataKey::from_bytes(&[11; 32]).unwrap();
    let workspace = WorkspaceId::new_v7();
    let credential = CredentialId::new_v7();
    let secret = SecretString::new("fake-repeated-secret".into());
    let first = dek.seal_secret(workspace, credential, &secret).unwrap();
    let second = dek.seal_secret(workspace, credential, &secret).unwrap();
    assert_ne!(first.nonce, second.nonce);
    assert!(first.ciphertext != second.ciphertext);
    for sealed in [&first, &second] {
        assert!(
            dek.open_secret(workspace, credential, sealed)
                .unwrap()
                .expose()
                == secret.expose()
        );
    }
    let mut swapped = first.clone();
    swapped.nonce = second.nonce;
    assert_eq!(
        dek.open_secret(workspace, credential, &swapped)
            .unwrap_err(),
        CryptoError::Decrypt
    );
    swapped = second;
    swapped.nonce = first.nonce;
    assert_eq!(
        dek.open_secret(workspace, credential, &swapped)
            .unwrap_err(),
        CryptoError::Decrypt
    );
}
