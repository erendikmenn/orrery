//! SEC: customer content stays out of log lines, metrics and error
//! responses (`docs/contracts/data-model.md` section 4.4), with every
//! request traced at the finest level. A canary sent as an attribute value,
//! a payload and an invalid body appears in no log line and no metric.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_ingest::testing::otlp::{attributes, request as otlp_request, span, span_id, trace_id};
use serde_json::json;
use support::{Fixture, ago, ended, request, root_run, send};
use tracing::instrument::WithSubscriber as _;

const CANARY: &str = "customer-content-canary@example.invalid";

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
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
async fn customer_content_reaches_no_log_line_or_metric() {
    let f = Fixture::new().await;
    let router = f.router();
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    async {
        // As a redacted attribute and as a kept one.
        let (t, s) = (trace_id(), span_id());
        let at = ago(1);
        let body = otlp_request(
            vec![],
            vec![span(
                t,
                s,
                None,
                "op",
                at,
                Some(at),
                attributes(&[
                    ("user.email", json!(CANARY)),
                    ("note", json!(CANARY)),
                    ("input.value", json!(CANARY)),
                    ("input.mime_type", json!("text/plain")),
                ]),
            )],
        );
        support::export_otlp(&router, &f.key, "app", &body).await;
        // As a LangSmith payload, and read back.
        let run = RunId::new_v7();
        let post = ended(
            root_run(run, ago(1), "app", "chain", "chain"),
            1,
            &json!({"answer": CANARY}),
            None,
        );
        f.ingest_batch(&router, &json!({"post": [post]})).await;
        let read = send(
            &router,
            request(
                Method::GET,
                &format!("/api/v1/runs/{run}"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(read.status, StatusCode::OK, "{}", read.body);
        assert!(read.body.to_string().contains(CANARY));
        // In bodies orrery refuses: the error names no value.
        for (path, bad) in [
            (
                "/langsmith/runs",
                json!({"id": "not-a-uuid", "name": CANARY}),
            ),
            ("/api/v1/projects", json!({"name": 1, "extra": CANARY})),
        ] {
            let answer = send(
                &router,
                request(Method::POST, path, Some(&f.key), Some(&bad)),
            )
            .await;
            assert!(!answer.status.is_success(), "{path}");
            assert!(!answer.body.to_string().contains(CANARY), "{}", answer.body);
        }
    }
    .with_subscriber(subscriber)
    .await;
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logs.len() > 1_000, "the capture holds trace-level lines");
    assert!(!logs.contains(CANARY));
    let metrics = orrery_core::metrics::encode();
    assert!(!metrics.contains(CANARY));
    f.drop().await;
}
