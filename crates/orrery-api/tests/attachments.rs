//! Signed attachment downloads over HTTP.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bytes::Bytes;
use orrery_api::attachments::signed_attachment_url;
use orrery_api::{AppParts, AppState, AuthConfig, AuthMode, Authenticator};
use orrery_blob::{ArchiveConfig, ArchiveWriter, BlobStore, UrlSigner};
use orrery_core::ids::{EventId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{Attachment, RunIdentity};
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_storage::{ClickHouseConfig, ClickHouseStorage, WriterConfig};
use tower::ServiceExt as _;
use url::Url;

/// A trace store that is never used by these routes (connections are
/// opened lazily).
fn unused_storage() -> ClickHouseStorage {
    ClickHouseStorage::new(ClickHouseConfig {
        url: "http://127.0.0.1:9".to_owned(),
        user: "orrery".to_owned(),
        password: "unused".to_owned().into(),
        database: "orrery".to_owned(),
        reads: orrery_storage::ReadLimits::default(),
        query_timeout: Duration::from_secs(5),
        writer: WriterConfig::default(),
    })
    .unwrap()
}

fn state(
    db: &TestDatabase,
    blob: &BlobStore,
    signer: Option<UrlSigner>,
    public: Option<Url>,
) -> AppState {
    AppState::new(AppParts {
        storage: Arc::new(unused_storage()),
        meta: db.meta.clone(),
        blob: blob.clone(),
        archive: Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default())),
        auth: Arc::new(Authenticator::new(
            db.meta.clone(),
            AuthMode::ApiKey,
            AuthConfig::default(),
        )),
        api: Some(orrery_api::ApiConfig::default()),
        ingest: None,
        url_signer: signer,
        public_url: public,
    })
}

fn signer() -> UrlSigner {
    UrlSigner::new(&SecretBytes::new(vec![5; 32])).unwrap()
}

async fn attachment(blob: &BlobStore, workspace: WorkspaceId, content_type: &str) -> Attachment {
    let identity = RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::new_v7(),
        trace_id: TraceId::new_v7(),
        run_id: RunId::new_v7(),
        start_time: Timestamp::now(),
    };
    let mut writer = blob
        .run_attachment_writer(&identity, EventId::new_v7(), 0, 1 << 20)
        .unwrap();
    writer
        .write(Bytes::from_static(b"<script>alert(1)</script>"))
        .await
        .unwrap();
    writer.finish("page.html", content_type).await.unwrap()
}

async fn get(state: &AppState, url: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let path = url
        .strip_prefix("http://orrery.test")
        .or_else(|| url.strip_prefix("https://orrery.example.com/base"))
        .unwrap_or(url);
    let response = orrery_api::router(state.clone())
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn signed_urls_download_their_attachment_as_a_file() {
    let db = TestDatabase::create().await;
    let dir = tempfile::tempdir().unwrap();
    let blob = BlobStore::open(&Url::from_directory_path(dir.path()).unwrap())
        .await
        .unwrap();
    let workspace = WorkspaceId::new_v7();
    #[allow(clippy::disallowed_methods)]
    let scope = WorkspaceScope::new(workspace);
    let stored = attachment(&blob, workspace, "text/html").await;
    let state = state(&db, &blob, Some(signer()), None);
    let base = Url::parse("http://orrery.test").unwrap();

    let url = signed_attachment_url(&state, &base, &scope, &stored).unwrap();
    assert!(
        url.starts_with("http://orrery.test/langsmith/attachments/"),
        "{url}"
    );
    let (status, headers, body) = get(&state, &url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"<script>alert(1)</script>");
    assert_eq!(headers[header::CONTENT_TYPE], "text/html");
    assert_eq!(headers[header::CONTENT_LENGTH], "25");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    let cache = headers[header::CACHE_CONTROL].to_str().unwrap();
    let max_age: i64 = cache
        .strip_prefix("private, max-age=")
        .unwrap()
        .parse()
        .unwrap();
    assert!((3_590..=3_600).contains(&max_age), "{cache}");

    // A tampered token, an expired one, and one signed with another key.
    let (path, token) = url.rsplit_once('/').unwrap();
    let mut tampered = token.to_owned();
    tampered.insert(0, 'A');
    assert_eq!(
        get(&state, &format!("{path}/{tampered}")).await.0,
        StatusCode::FORBIDDEN
    );
    let expired = signer().sign(&scope, &stored.blob_key, "text/html", 1);
    let (status, _, body) = get(&state, &format!("/langsmith/attachments/{expired}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["detail"],
        "invalid or expired attachment URL"
    );
    let foreign = UrlSigner::new(&SecretBytes::new(vec![6; 32]))
        .unwrap()
        .sign(&scope, &stored.blob_key, "text/html", i64::MAX);
    assert_eq!(
        get(&state, &format!("/langsmith/attachments/{foreign}"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // A content type that is not a valid header value is served as bytes.
    let mut odd_attachment = stored.clone();
    odd_attachment.content_type = "text/\nhtml".to_owned();
    let odd = signer().sign_attachment(&scope, &odd_attachment, i64::MAX);
    let (status, headers, _) = get(&state, &format!("/langsmith/attachments/{odd}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");

    // A signed URL whose blob is gone.
    std::fs::remove_file(dir.path().join(&stored.blob_key)).unwrap();
    assert_eq!(get(&state, &url).await.0, StatusCode::NOT_FOUND);

    state.archive().shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_public_url_is_the_base_and_unsigned_processes_serve_nothing() {
    let db = TestDatabase::create().await;
    let blob = BlobStore::in_memory();
    let workspace = WorkspaceId::new_v7();
    #[allow(clippy::disallowed_methods)]
    let scope = WorkspaceScope::new(workspace);
    let stored = attachment(&blob, workspace, "image/png").await;

    let public = Url::parse("https://orrery.example.com/base").unwrap();
    let state_with_public = state(&db, &blob, Some(signer()), Some(public));
    let url = signed_attachment_url(
        &state_with_public,
        &Url::parse("http://internal:8484").unwrap(),
        &scope,
        &stored,
    )
    .unwrap();
    assert!(
        url.starts_with("https://orrery.example.com/base/langsmith/attachments/"),
        "{url}"
    );

    // Without a signing key: no URLs, and the route is not served (the
    // LangSmith surface answers 501 for what it does not serve, never
    // 404).
    let unsigned = state(&db, &blob, None, None);
    assert_eq!(
        signed_attachment_url(
            &unsigned,
            &Url::parse("http://orrery.test").unwrap(),
            &scope,
            &stored
        ),
        None
    );
    let token = url.rsplit_once('/').unwrap().1;
    assert_eq!(
        get(&unsigned, &format!("/langsmith/attachments/{token}"))
            .await
            .0,
        StatusCode::NOT_IMPLEMENTED
    );

    state_with_public.archive().shutdown().await;
    unsigned.archive().shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn attachment_downloads_follow_the_role_and_signer_matrix() {
    let db = TestDatabase::create().await;
    let blob = BlobStore::in_memory();
    let storage = Arc::new(unused_storage());
    let archive = Arc::new(ArchiveWriter::start(blob.clone(), ArchiveConfig::default()));
    let ingest = orrery_ingest::Ingest::start(
        orrery_ingest::IngestStores {
            storage: storage.clone(),
            meta: db.meta.clone(),
            blob: blob.clone(),
            archive: archive.clone(),
        },
        orrery_ingest::IngestConfig::default(),
    );
    for (api_role, ingest_role) in [(true, true), (true, false), (false, true), (false, false)] {
        for signed in [false, true] {
            let state = AppState::new(AppParts {
                storage: storage.clone(),
                meta: db.meta.clone(),
                blob: blob.clone(),
                archive: archive.clone(),
                auth: Arc::new(Authenticator::new(
                    db.meta.clone(),
                    AuthMode::ApiKey,
                    AuthConfig::default(),
                )),
                api: api_role.then(orrery_api::ApiConfig::default),
                ingest: ingest_role.then(|| ingest.clone()),
                url_signer: signed.then(signer),
                public_url: None,
            });
            let expected = if signed && (api_role || ingest_role) {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::NOT_IMPLEMENTED
            };
            assert_eq!(
                get(&state, "/langsmith/attachments/invalid-token").await.0,
                expected,
                "api={api_role} ingest={ingest_role} signed={signed}"
            );
        }
    }
    ingest.shutdown().await;
    archive.shutdown().await;
    db.drop().await;
}
