//! The one warning a LangSmith request logs for all its dropped operations
//! (`docs/contracts/langsmith-compat.md` section 2.5), against real
//! ClickHouse and Postgres. Alone in its test binary: it captures the log
//! of its thread, and a callsite that another test's thread reached first
//! (without a subscriber) may otherwise not log to it.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use orrery_core::ids::RunId;
use orrery_core::time::Timestamp;
use orrery_ingest::testing::dotted_order;
use serde_json::json;

use crate::common::{Harness, chunked};

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

fn rfc(time: Timestamp) -> String {
    time.to_rfc3339()
}

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

/// A log writer that keeps what it is given.
#[derive(Clone, Default)]
struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_request_that_drops_many_operations_logs_one_warning() {
    let h = Harness::new().await;
    let start = now_minus(5);
    let good = RunId::new_v7();
    let mut posts = vec![json!({
        "id": good.to_string(), "trace_id": good.to_string(),
        "dotted_order": dotted_order(None, start, good), "start_time": rfc(start),
    })];
    posts.extend(std::iter::repeat_n(json!(7), 2_000));
    let body = json!({ "post": posts });
    // The test runs on one thread: the request logs on it.
    let captured = CapturedLog::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let outcome = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&bytes(&body)),
        )
        .await
        .unwrap();
    drop(guard);
    assert_eq!((outcome.accepted, outcome.rejected), (1, 2_000));
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let warnings: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("dropped"))
        .collect();
    assert_eq!(warnings.len(), 1, "{} warnings", warnings.len());
    assert!(warnings[0].contains("dropped=2000"), "{}", warnings[0]);
    assert!(warnings[0].contains("invalid_json=2000"), "{}", warnings[0]);
    assert!(log.len() < 4_096, "{} bytes of log", log.len());
    h.drop().await;
}
