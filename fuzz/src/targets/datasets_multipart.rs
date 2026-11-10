//! F-22: multipart example writes, through the real reader. Parts are
//! counted, a draft per main part; attachments stream to the blob store,
//! and read back as they were sent.

use std::path::PathBuf;
use std::time::Duration;

use arbitrary::Unstructured;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use bytes::Bytes;
use futures_util::stream;
use memchr::memmem;
use orrery_api::datasets::multipart::{Kind, kept_attachments, read};
use orrery_api::datasets::write::{Draft, DraftCreate, Upload};
use orrery_blob::{ATTACHMENT_BUFFER_BYTES, BlobStore, collect};
use orrery_core::ids::{DatasetId, WorkspaceId, WorkspaceScope};
use orrery_ingest::budget::MemoryBudget;

use crate::alloc::{mark, peak_since};

pub const BOUNDARY: &str = "orrery-fuzz";

const EXAMPLE: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";

/// The chunks of a body whose memory the oracle measures, as a body arrives.
const CHUNK_BYTES: usize = 16 * 1024;

/// A size past what the upload buffers: one buffer, and up to four parts in
/// flight of the same size. Holding the attachment in memory holds more.
const LARGE_ATTACHMENT_BYTES: usize = 6 * ATTACHMENT_BUFFER_BYTES;

/// What reading the body may hold: the buffer of the upload, the four parts
/// `object_store` has in flight, the chunks and the request's own. Below the
/// attachment, so holding it whole, in any buffer, fails.
const STREAM_BOUND: usize = 5 * ATTACHMENT_BUFFER_BYTES + 1024 * 1024;

fn multipart_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&format!("multipart/form-data; boundary={BOUNDARY}")).unwrap(),
    );
    headers
}

fn scope() -> WorkspaceScope {
    WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil()))
}

fn chunked_body(body: Bytes) -> Body {
    let chunks: Vec<Result<Bytes, std::convert::Infallible>> = (0..body.len())
        .step_by(CHUNK_BYTES)
        .map(|at| Ok(body.slice(at..body.len().min(at + CHUNK_BYTES))))
        .collect();
    Body::from_stream(stream::iter(chunks))
}

async fn check(create: bool, body: &[u8]) {
    let kind = if create { Kind::Create } else { Kind::Update };

    let blob = BlobStore::in_memory();
    let dataset = DatasetId::from_uuid(uuid::Uuid::nil());
    let mut upload = Upload::new(scope());
    let budget = MemoryBudget::new(256 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();
    let outcome = read(
        &blob,
        &mut upload,
        (dataset, kind),
        &multipart_headers(),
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

fn part(body: &mut Vec<u8>, name: &str, data: &[u8]) {
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

/// A body of one example with `attachments`, whose bytes are arbitrary.
fn structured_body(attachments: &[(String, Vec<u8>)]) -> Bytes {
    let mut body = Vec::new();
    part(&mut body, EXAMPLE, b"{}");
    for (name, content) in attachments {
        part(&mut body, &format!("{EXAMPLE}.attachment.{name}"), content);
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    Bytes::from(body)
}

/// Whether `content`, inside a part, could end it: the delimiter of its
/// boundary, or the beginning of one at the end of the content.
fn holds_boundary(content: &[u8]) -> bool {
    let delimiter = format!("--{BOUNDARY}");
    memmem::find(content, delimiter.as_bytes()).is_some() || content.ends_with(b"-") || content.ends_with(b"\r")
}

/// Reads a well-formed body into its one create draft.
async fn read_create(blob: &BlobStore, upload: &mut Upload, body: Bytes) -> DraftCreate {
    let mut reservation =
        MemoryBudget::new(1024 * 1024 * 1024, Duration::ZERO).reservation();
    let dataset = DatasetId::from_uuid(uuid::Uuid::nil());
    let mut drafts = read(
        blob,
        upload,
        (dataset, Kind::Create),
        &multipart_headers(),
        chunked_body(body),
        &mut reservation,
    )
    .await
    .map_err(|err| err.message)
    .expect("a well-formed body is read");
    let Some(Draft::Create(create)) = drafts.pop() else {
        panic!("a create draft for the main part");
    };
    create
}

/// What the write stored under each name reads back as what was sent.
async fn assert_stored_as_sent(
    blob: &BlobStore,
    create: &DraftCreate,
    attachments: &[(String, Vec<u8>)],
) {
    assert_eq!(create.attachments.len(), attachments.len());
    for (name, content) in attachments {
        let stored = create.attachments.get(name).expect("the attachment was stored");
        let stream = blob
            .open_attachment(&scope(), &stored.blob_key)
            .await
            .expect("the attachment can be read");
        let read_back = collect(stream).await.expect("the attachment is read");
        assert_eq!(&read_back, content, "attachment {name}");
        assert_eq!(stored.size_bytes, content.len() as u64);
    }
}

/// Attachments of arbitrary bytes: every byte is stored and comes back.
async fn attachments_read_back(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let count = 1 + usize::from(u.arbitrary::<u8>().unwrap_or(0) % 8);
    let rest = u.take_rest();
    let length = rest.len().div_ceil(count).max(1);
    let attachments: Vec<(String, Vec<u8>)> = (0..count)
        .map(|index| {
            let content = rest.chunks(length).nth(index).unwrap_or_default().to_vec();
            (format!("attachment-{index}"), content)
        })
        .collect();
    // A boundary inside an attachment ends the part: that body is not
    // well-formed, and its refusal is the product's business.
    if attachments.iter().any(|(_, content)| holds_boundary(content)) {
        return;
    }
    let body = structured_body(&attachments);
    let blob = BlobStore::in_memory();
    let mut upload = Upload::new(scope());
    let create = read_create(&blob, &mut upload, body).await;
    assert_stored_as_sent(&blob, &create, &attachments).await;
}

/// A directory for one process's large attachments, removed afterwards.
fn large_attachment_directory() -> PathBuf {
    std::env::temp_dir().join(format!("orrery-fuzz-datasets-{}", std::process::id()))
}

/// An attachment past the upload buffer is written as it arrives: what the
/// read holds does not grow with the attachment. On disk, whose bytes do not
/// count against this process's allocator, and the bytes are verified.
async fn large_attachment_streams(unit: &[u8]) {
    let unit = if unit.is_empty() { b"x" } else { unit };
    let content = unit.repeat(LARGE_ATTACHMENT_BYTES / unit.len() + 1);
    if holds_boundary(&content) {
        return;
    }
    let attachments = vec![("large".to_owned(), content)];
    let body = structured_body(&attachments);
    let dir = large_attachment_directory();
    let url = url::Url::from_directory_path(&dir).unwrap();
    let blob = BlobStore::open(&url).await.unwrap();
    let mut upload = Upload::new(scope());
    let start = mark();
    let create = read_create(&blob, &mut upload, body).await;
    let built = peak_since(start);
    assert_stored_as_sent(&blob, &create, &attachments).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(built <= STREAM_BOUND, "built {built} reading a body of {} bytes", attachments[0].1.len());
}

pub fn run(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    // A structured body: arbitrary bytes in attachments that must read back.
    if mode == 0xB0 {
        crate::block_on(large_attachment_streams(&rest[..rest.len().min(32)]));
    } else if mode & 2 == 2 {
        crate::block_on(attachments_read_back(rest));
    } else {
        crate::block_on(check(mode & 1 == 1, rest));
    }
    if let Ok(value) = orrery_ingest::json::parse(data)
        && let Ok(kept) = kept_attachments(value)
    {
        assert!(kept.retain.iter().all(|name| !name.is_empty()));
        assert!(kept.rename.iter().all(|(old, new)| !old.is_empty() && !new.is_empty()));
    }
}
