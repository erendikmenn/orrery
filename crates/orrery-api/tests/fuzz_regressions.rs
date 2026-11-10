//! What a multipart example write reserves covers what reading it builds,
//! measured with a counting allocator: the `datasets_multipart` fuzz target's
//! oracle, on the bodies that found a gap in it.

#![allow(
    clippy::disallowed_methods,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    unsafe_code
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use orrery_api::datasets::multipart::{Kind, read};
use orrery_api::datasets::write::{Draft, Upload};
use orrery_blob::BlobStore;
use orrery_core::ids::{DatasetId, WorkspaceId, WorkspaceScope};
use orrery_ingest::budget::MemoryBudget;

const BOUNDARY: &str = "fuzz";
const EXAMPLE: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

/// The system allocator, counted per thread so tests running at once do not
/// disturb each other's measurements.
struct Counting;

fn grew(bytes: usize) {
    // A thread being torn down has no counters left: nothing measures it.
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrank(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
}

// SAFETY: every call is forwarded to `System` unchanged; the counters do not
// affect the memory returned, and they allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrank(layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            grew(new_size - layout.size());
        } else {
            shrank(layout.size() - new_size);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn part(body: &mut Vec<u8>, name: &str, data: &[u8]) {
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: application/json\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

/// Reads `body` from `blob`, and what it built and reserved. The body is
/// held by the caller, and is not part of what reading it builds.
async fn read_body(blob: &BlobStore, body: Vec<u8>) -> (usize, usize, Vec<Draft>) {
    let scope = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil()));
    let mut upload = Upload::new(scope);
    let budget = MemoryBudget::new(4 * 1024 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&format!("multipart/form-data; boundary={BOUNDARY}")).unwrap(),
    );
    let start = LIVE.get();
    PEAK.set(start);
    let drafts = read(
        blob,
        &mut upload,
        (DatasetId::from_uuid(uuid::Uuid::nil()), Kind::Create),
        &headers,
        Body::from(body),
        &mut reservation,
    )
    .await
    .map_err(|err| err.message)
    .unwrap();
    (PEAK.get() - start, reservation.reserved(), drafts)
}

/// One example whose inputs part holds `text` as a JSON string.
fn inputs_body(text: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(text.len() + 512);
    part(&mut body, EXAMPLE, b"{}");
    let inputs = [br#"{"t":""#.as_slice(), text, br#""}"#].concat();
    part(&mut body, &format!("{EXAMPLE}.inputs"), &inputs);
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// Invalid UTF-8 triples as it is repaired and the tree holds it again: 8 MiB
/// built 50 MB against the 18 MB that two copies of its bytes reserved. Text
/// just past a power of two is where a growing buffer holds the most.
#[tokio::test(flavor = "current_thread")]
async fn multipart_examples_reserve_the_text_decoding_builds() {
    let large = 2 * 1024 * 1024 + 64;
    for text in [
        vec![0xff; 8 * 1024 * 1024],
        vec![b'x'; large],
        vec![0xff; large],
    ] {
        let blob = BlobStore::in_memory();
        let body = inputs_body(&text);
        let bytes = body.len();
        let (built, reserved, drafts) = read_body(&blob, body).await;
        assert_eq!(drafts.len(), 1);
        assert!(
            built <= reserved,
            "built {built} of {reserved} reserved for a body of {bytes} bytes",
        );
    }
}

/// A part of many small values builds a map for every object, whatever the
/// bytes of its text.
#[tokio::test(flavor = "current_thread")]
async fn multipart_examples_reserve_the_values_they_hold() {
    let objects = vec![r#"{"a":0}"#; 20_000].join(",");
    let inputs = format!(r#"{{"t":[{objects}]}}"#);
    let mut body = Vec::new();
    part(&mut body, EXAMPLE, b"{}");
    part(&mut body, &format!("{EXAMPLE}.inputs"), inputs.as_bytes());
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let blob = BlobStore::in_memory();
    let (built, reserved, drafts) = read_body(&blob, body).await;
    assert_eq!(drafts.len(), 1);
    assert!(built <= reserved, "built {built} of {reserved} reserved");
}

/// Attachments stream to the store, but their names stay in the draft.
#[tokio::test(flavor = "current_thread")]
async fn multipart_examples_reserve_attachment_names() {
    let dir = tempfile::tempdir().unwrap();
    // On disk: the bytes of an in-memory store would count as the request's.
    let url = url::Url::from_directory_path(dir.path()).unwrap();
    let blob = BlobStore::open(&url).await.unwrap();
    let mut body = Vec::new();
    for example in 0..10 {
        let id = format!("01a17e76-9c64-738e-9cc4-e33934b7a2{example:02x}");
        part(&mut body, &id, b"{}");
        for index in 0..100 {
            let name = format!("{index:0>1024}");
            part(&mut body, &format!("{id}.attachment.{name}"), b"x");
        }
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let (built, reserved, drafts) = read_body(&blob, body).await;
    assert_eq!(drafts.len(), 10);
    assert!(built <= reserved, "built {built} of {reserved} reserved");
}
