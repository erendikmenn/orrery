//! Inspect owned header allocations on a connection failure, before HTTP
//! serialization. Only this test binary replaces the allocator.
#![allow(unsafe_code, clippy::unwrap_used)]
use bytes::Bytes;
use orrery_core::secret::SecretString;
use orrery_llm::{ChatCall, EgressPolicy, LlmClient, LlmConfig, Roots, SystemResolver};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

const CANARY: &[u8] = b"fake-owned-header-canary-0123456789";
static CHECK: AtomicBool = AtomicBool::new(false);
static UNCLEARED: AtomicUsize = AtomicUsize::new(0);
struct InspectingAllocator;

// SAFETY: allocation/deallocation are delegated with identical layouts to
// System. Zero initialization makes every allocated byte readable, including
// spare capacity; scanning happens before deallocation, never afterward.
unsafe impl GlobalAlloc for InspectingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if CHECK.load(Ordering::Relaxed) && layout.size() >= CANARY.len() {
            let bytes = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
            if bytes.windows(CANARY.len()).any(|window| window == CANARY) {
                UNCLEARED.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: InspectingAllocator = InspectingAllocator;

#[tokio::test]
async fn failed_connect_releases_owned_authorization_without_plaintext() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint =
        url::Url::parse(&format!("http://{}/v1", listener.local_addr().unwrap())).unwrap();
    drop(listener); // Refuse TCP: no HTTP serialization copies are involved.
    let client = LlmClient::with_resolver(
        EgressPolicy::new(&["127.0.0.1".to_owned()], true).unwrap(),
        LlmConfig {
            connect_timeout: Duration::from_millis(100),
            timeout: Duration::from_secs(1),
            max_response_bytes: 1024,
        },
        Arc::new(SystemResolver),
        Roots::Empty,
    )
    .unwrap();
    let secret = SecretString::new(String::from_utf8(CANARY.to_vec()).unwrap());
    CHECK.store(true, Ordering::Relaxed);
    let result = client
        .chat_completion(ChatCall {
            base_url: &endpoint,
            api_key: &secret,
            extra_headers: &BTreeMap::new(),
            body: Bytes::from_static(b"{}"),
        })
        .await;
    drop(client);
    drop(secret);
    tokio::task::yield_now().await;
    CHECK.store(false, Ordering::Relaxed);
    assert!(result.is_err());
    assert_eq!(
        UNCLEARED.load(Ordering::Relaxed),
        0,
        "owned bearer storage was not cleared"
    );
}
