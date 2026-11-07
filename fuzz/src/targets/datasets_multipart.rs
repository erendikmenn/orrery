//! F-22: multipart example writes, through the real reader. Attachments
//! stream to the blob store and every draft comes from a main part.

use std::time::Duration;

use arbitrary::Unstructured;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use memchr::memmem;
use orrery_api::datasets::multipart::{Kind, kept_attachments, read};
use orrery_api::datasets::write::{Draft, Upload};
use orrery_blob::BlobStore;
use orrery_core::ids::{DatasetId, WorkspaceId, WorkspaceScope};
use orrery_ingest::budget::MemoryBudget;

pub const BOUNDARY: &str = "orrery-fuzz";

async fn check(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let create = u.arbitrary::<bool>().unwrap_or(true);
    let body = u.take_rest();
    let kind = if create { Kind::Create } else { Kind::Update };

    let blob = BlobStore::in_memory();
    let scope = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil()));
    let dataset = DatasetId::from_uuid(uuid::Uuid::nil());
    let mut upload = Upload::new(scope);
    let budget = MemoryBudget::new(256 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&format!("multipart/form-data; boundary={BOUNDARY}")).unwrap(),
    );
    let outcome = read(
        &blob,
        &mut upload,
        (dataset, kind),
        &headers,
        Body::from(body.to_vec()),
        &mut reservation,
    )
    .await;
    let Ok(drafts) = outcome else { return };

    // Parts are counted: a draft per main part, no more than the boundaries.
    let delimiter = format!("--{BOUNDARY}");
    let parts = memmem::find_iter(body, delimiter.as_bytes()).count();
    assert!(!drafts.is_empty());
    assert!(drafts.len() <= parts);
    let attachments: usize = drafts
        .iter()
        .map(|draft| match draft {
            Draft::Create(create) => create.attachments.len(),
            Draft::Update(update) => update.attachments.len(),
            Draft::Delete(_) => 0,
        })
        .sum();
    assert!(drafts.len() + attachments <= parts);
    for draft in &drafts {
        assert_eq!(matches!(draft, Draft::Create(_)), create);
    }
}

pub fn run(data: &[u8]) {
    crate::block_on(check(data));
    if let Ok(value) = orrery_ingest::json::parse(data)
        && let Ok(kept) = kept_attachments(value)
    {
        assert!(kept.retain.iter().all(|name| !name.is_empty()));
        assert!(kept.rename.iter().all(|(old, new)| !old.is_empty() && !new.is_empty()));
    }
}
