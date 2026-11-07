//! BYOK provider credentials against a real Postgres: envelope encryption
//! at rest, decryption only in place, master key rotation and
//! crypto-shredding.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use std::collections::BTreeMap;

use common::TestDb;
use orrery_core::crypto::{CryptoError, LocalKeyWrapper, MasterKey};
use orrery_core::ids::CredentialId;
use orrery_core::patch::Patch;
use orrery_core::secret::SecretString;
use orrery_core::time::Timestamp;
use orrery_meta::{
    CREDENTIAL_IN_USE_CONSTRAINT, CREDENTIAL_NAME_CONSTRAINT, CredentialUpdate, MetaError,
    NewCredential,
};

const SECRET: &str = "sk-or-v1-plaintext-that-must-never-be-stored";

fn wrapper(current: u8, previous: &[u8]) -> LocalKeyWrapper {
    LocalKeyWrapper::new(
        MasterKey::new(&[current; 32]).unwrap(),
        previous
            .iter()
            .map(|b| MasterKey::new(&[*b; 32]).unwrap())
            .collect(),
    )
}

fn new(name: &str, secret: &str) -> NewCredential {
    NewCredential {
        name: name.to_owned(),
        base_url: "https://openrouter.ai/api/v1".to_owned(),
        default_model: Some("anthropic/claude-haiku-5.5".to_owned()),
        extra_headers: BTreeMap::from([("HTTP-Referer".to_owned(), "orrery".to_owned())]),
        requests_per_minute: Some(60),
        tokens_per_minute: None,
        api_key: SecretString::new(secret.to_owned()),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn secrets_are_stored_encrypted_and_decrypt_only_in_place() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let credentials = db.meta.provider_credentials();
    let keys = wrapper(1, &[]);

    let first = credentials
        .create(&scope, new("openrouter", SECRET), &keys)
        .await
        .unwrap();
    assert_eq!(first.provider, "openai_compatible");
    assert_eq!(first.requests_per_minute, Some(60));
    assert_eq!(first.extra_headers["HTTP-Referer"], "orrery");
    let second = credentials
        .create(&scope, new("other", "sk-second"), &keys)
        .await
        .unwrap();
    // One data key per workspace, wrapped by the master key.
    let workspace_keys: Vec<(String, i32)> = sqlx::query_as(
        "SELECT master_key_id, octet_length(wrapped_key) FROM workspace_keys \
         WHERE workspace_id = $1",
    )
    .bind(scope.workspace_id().as_uuid())
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(workspace_keys, [(keys.current_key_id_owned(), 48)]);
    // The plaintext is nowhere in the database.
    for table in ["provider_credentials", "workspace_keys"] {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(t)::text FROM {table} t"
        )))
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(rows.iter().all(|row| !row.contains(SECRET)), "{table}");
        let hex: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT encode(t::text::bytea, 'escape') FROM {table} t"
        )))
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(hex.iter().all(|row| !row.contains(SECRET)), "{table}");
    }

    let used = credentials
        .decrypt(&scope, first.id, &keys)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.api_key.expose(), SECRET);
    assert_eq!(used.credential, first);
    // Another workspace finds nothing.
    assert!(
        credentials
            .decrypt(&other, first.id, &keys)
            .await
            .unwrap()
            .is_none()
    );
    assert!(credentials.get(&other, first.id).await.unwrap().is_none());
    assert!(credentials.list(&other).await.unwrap().is_empty());
    assert_eq!(
        credentials.list(&scope).await.unwrap(),
        [first.clone(), second.clone()]
    );

    // A ciphertext moved to another credential does not decrypt there.
    sqlx::query(
        "UPDATE provider_credentials SET \
             (secret_ciphertext, secret_nonce) = \
             (SELECT secret_ciphertext, secret_nonce FROM provider_credentials WHERE id = $1) \
         WHERE id = $2",
    )
    .bind(first.id.as_uuid())
    .bind(second.id.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    assert!(matches!(
        credentials.decrypt(&scope, second.id, &keys).await,
        Err(MetaError::Encryption(CryptoError::Decrypt))
    ));

    // Names are unique per workspace.
    let err = credentials
        .create(&scope, new("openrouter", "x"), &keys)
        .await
        .unwrap_err();
    assert!(err.violates(CREDENTIAL_NAME_CONSTRAINT), "{err}");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn updates_rotate_secrets_and_patch_fields() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let credentials = db.meta.provider_credentials();
    let keys = wrapper(1, &[]);
    let stored = credentials
        .create(&scope, new("openrouter", SECRET), &keys)
        .await
        .unwrap();
    let updated = credentials
        .update(
            &scope,
            stored.id,
            CredentialUpdate {
                name: Some("renamed".to_owned()),
                default_model: Patch::Clear,
                tokens_per_minute: Patch::Set(10_000),
                api_key: Some(SecretString::new("sk-rotated".to_owned())),
                ..CredentialUpdate::default()
            },
            &keys,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.default_model, None);
    assert_eq!(updated.tokens_per_minute, Some(10_000));
    assert_eq!(updated.requests_per_minute, Some(60));
    assert_eq!(updated.base_url, stored.base_url);
    let used = credentials
        .decrypt(&scope, stored.id, &keys)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.api_key.expose(), "sk-rotated");
    assert!(
        credentials
            .update(
                &scope,
                CredentialId::new_v7(),
                CredentialUpdate::default(),
                &keys
            )
            .await
            .unwrap()
            .is_none()
    );

    // A credential an evaluator uses cannot be deleted.
    sqlx::query(
        "INSERT INTO evaluators (workspace_id, name, kind, config, provider_credential_id) \
         VALUES ($1, 'judge', 'llm_judge', '{}', $2)",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(stored.id.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    let err = credentials.delete(&scope, stored.id).await.unwrap_err();
    assert!(err.violates(CREDENTIAL_IN_USE_CONSTRAINT), "{err}");
    sqlx::query("DELETE FROM evaluators")
        .execute(db.pool())
        .await
        .unwrap();
    assert!(credentials.delete(&scope, stored.id).await.unwrap());
    assert!(!credentials.delete(&scope, stored.id).await.unwrap());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn rotation_rewraps_keys_and_shredding_destroys_them() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let credentials = db.meta.provider_credentials();
    let old = wrapper(1, &[]);
    let stored = credentials
        .create(&scope, new("openrouter", SECRET), &old)
        .await
        .unwrap();
    let kept = credentials
        .create(&other, new("openrouter", "sk-other"), &old)
        .await
        .unwrap();

    // A process with only the new master key cannot read them yet.
    let new_only = wrapper(2, &[]);
    assert!(matches!(
        credentials.decrypt(&scope, stored.id, &new_only).await,
        Err(MetaError::Encryption(CryptoError::UnknownMasterKey(_)))
    ));
    // The rotation rewraps every data key under the new key.
    let rotating = wrapper(2, &[1]);
    let report = credentials.rewrap_keys(&rotating).await.unwrap();
    assert_eq!(report.rewrapped, 2);
    assert_eq!(
        credentials.rewrap_keys(&rotating).await.unwrap().rewrapped,
        0
    );
    let used = credentials
        .decrypt(&scope, stored.id, &new_only)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(used.api_key.expose(), SECRET);
    assert!(matches!(
        credentials.decrypt(&scope, stored.id, &old).await,
        Err(MetaError::Encryption(CryptoError::UnknownMasterKey(_)))
    ));

    // Shredding destroys the workspace's keys: its secrets are gone for
    // any master key, other workspaces are untouched.
    assert_eq!(credentials.shred(&scope).await.unwrap(), 1);
    for keys in [&new_only, &rotating] {
        assert!(matches!(
            credentials.decrypt(&scope, stored.id, keys).await,
            Err(MetaError::Encryption(_))
        ));
    }
    assert!(
        credentials
            .decrypt(&other, kept.id, &new_only)
            .await
            .unwrap()
            .is_some()
    );
    // The credential is usable again once its secret is stored again,
    // under a new data key.
    credentials
        .update(
            &scope,
            stored.id,
            CredentialUpdate {
                api_key: Some(SecretString::new("sk-again".to_owned())),
                ..CredentialUpdate::default()
            },
            &new_only,
        )
        .await
        .unwrap();
    let again = credentials
        .decrypt(&scope, stored.id, &new_only)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.api_key.expose(), "sk-again");
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workspace_keys WHERE workspace_id = $1 AND retired_at IS NULL",
    )
    .bind(scope.workspace_id().as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(active, 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_first_credentials_share_one_data_key() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let mut tasks = Vec::new();
    for i in 0..8 {
        let meta = db.meta.clone();
        tasks.push(tokio::spawn(async move {
            let keys = wrapper(1, &[]);
            meta.provider_credentials()
                .create(&scope, new(&format!("c{i}"), "sk"), &keys)
                .await
                .unwrap()
        }));
    }
    let mut created = Vec::new();
    for task in tasks {
        created.push(task.await.unwrap());
    }
    let keys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workspace_keys WHERE workspace_id = $1")
            .bind(scope.workspace_id().as_uuid())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(keys, 1);
    let wrapper = wrapper(1, &[]);
    for credential in created {
        assert!(
            db.meta
                .provider_credentials()
                .decrypt(&scope, credential.id, &wrapper)
                .await
                .unwrap()
                .is_some()
        );
    }
    db.drop().await;
}

/// The current key id as an owned string.
trait OwnedKeyId {
    fn current_key_id_owned(&self) -> String;
}

impl OwnedKeyId for LocalKeyWrapper {
    fn current_key_id_owned(&self) -> String {
        orrery_core::crypto::KeyWrapper::current_key_id(self).to_owned()
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn decrypt_reads_routing_and_secret_from_one_snapshot() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    use tokio::sync::Notify;

    let db = TestDb::new().await;
    let scope = db.scope().await;
    let keys = wrapper(1, &[]);
    let original = db
        .meta
        .provider_credentials()
        .create(&scope, new("snapshot", "fake-before"), &keys)
        .await
        .unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let read = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    // Pause the first read's connection release. With a one-connection
    // pool, a second query cannot start until the concurrent PATCH commits.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_release({
            let armed = Arc::clone(&armed);
            let read = Arc::clone(&read);
            let resume = Arc::clone(&resume);
            move |_, _| {
                let pause = armed.swap(false, Ordering::SeqCst);
                let read = Arc::clone(&read);
                let resume = Arc::clone(&resume);
                Box::pin(async move {
                    if pause {
                        read.notify_one();
                        resume.notified().await;
                    }
                    Ok(true)
                })
            }
        })
        .connect_with(db.pool().connect_options().as_ref().clone())
        .await
        .unwrap();
    let reader = orrery_meta::MetaStore::new(pool.clone());
    armed.store(true, Ordering::SeqCst);
    let id = original.id;
    let task = tokio::spawn(async move {
        reader
            .provider_credentials()
            .decrypt(&scope, id, &wrapper(1, &[]))
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), read.notified())
        .await
        .unwrap();
    db.meta
        .provider_credentials()
        .update(
            &scope,
            id,
            CredentialUpdate {
                base_url: Some("https://new.example/v1".to_owned()),
                extra_headers: Some(BTreeMap::from([("X-Routing".to_owned(), "new".to_owned())])),
                api_key: Some(SecretString::new("fake-after".to_owned())),
                ..CredentialUpdate::default()
            },
            &keys,
        )
        .await
        .unwrap()
        .unwrap();
    resume.notify_one();
    let used = task.await.unwrap().unwrap().unwrap();
    let consistent = if used.credential.base_url == original.base_url {
        used.api_key.expose() == "fake-before"
            && used.credential.extra_headers == original.extra_headers
    } else {
        used.api_key.expose() == "fake-after"
            && used
                .credential
                .extra_headers
                .get("X-Routing")
                .map(String::as_str)
                == Some("new")
    };
    pool.close().await;
    db.drop().await;
    assert!(
        consistent,
        "a call must never combine routing and a secret from different versions"
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_credential_is_read_by_id_only_in_its_workspace() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let credentials = db.meta.provider_credentials();
    let keys = wrapper(1, &[]);
    let stored = credentials
        .create(&scope, new("openrouter", SECRET), &keys)
        .await
        .unwrap();
    credentials
        .create(&scope, new("other", "sk-second"), &keys)
        .await
        .unwrap();

    assert_eq!(
        credentials.get(&scope, stored.id).await.unwrap(),
        Some(stored.clone())
    );
    assert_eq!(credentials.get(&other, stored.id).await.unwrap(), None);
    assert_eq!(
        credentials
            .get(&scope, CredentialId::new_v7())
            .await
            .unwrap(),
        None
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_use_moves_last_used_forward_for_that_credential_only() {
    let db = TestDb::new().await;
    let (scope, other) = (db.scope().await, db.scope().await);
    let credentials = db.meta.provider_credentials();
    let keys = wrapper(1, &[]);
    let used = credentials
        .create(&scope, new("used", SECRET), &keys)
        .await
        .unwrap();
    let idle = credentials
        .create(&scope, new("idle", "sk-second"), &keys)
        .await
        .unwrap();
    assert_eq!(used.last_used_at, None);
    let last_used = async || {
        let read = credentials.get(&scope, used.id).await.unwrap().unwrap();
        read.last_used_at
    };
    let first = Timestamp::from_micros(1_800_000_000_000_000);
    let later = first.saturating_add_micros(1);

    credentials.touch(&scope, used.id, first).await.unwrap();
    assert_eq!(last_used().await, Some(first));
    credentials.touch(&scope, used.id, later).await.unwrap();
    assert_eq!(last_used().await, Some(later));
    // Uses are recorded in the background, so a late one can arrive last.
    credentials.touch(&scope, used.id, first).await.unwrap();
    assert_eq!(last_used().await, Some(later));
    // Another workspace cannot touch it, whatever the time.
    let latest = later.saturating_add_micros(1);
    credentials.touch(&other, used.id, latest).await.unwrap();
    assert_eq!(last_used().await, Some(later));

    // A use is not a change, and it does not reach the workspace's others.
    let read = credentials.get(&scope, used.id).await.unwrap().unwrap();
    assert_eq!(read.updated_at, used.updated_at);
    let untouched = credentials.get(&scope, idle.id).await.unwrap();
    assert_eq!(untouched, Some(idle));
    db.drop().await;
}
