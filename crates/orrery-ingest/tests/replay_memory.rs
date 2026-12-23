//! CWE-400: compressed replay records keep their decoded-memory reservation
//! while a full real writer has not admitted their batches.
#![allow(clippy::unwrap_used)]
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Harness, chunked};
use orrery_core::ids::{RunId, WorkspaceScope};
use orrery_core::metrics::{BudgetLabels, metrics};
use orrery_core::time::Timestamp;
use orrery_ingest::testing::gzip;
use orrery_ingest::{Ingest, IngestConfig, IngestStores, ReplayMode, RequestInfo};
use orrery_storage::testing::TestClickHouse;
use serde_json::json;

const MIB: usize = 1024 * 1024;
const PAYLOAD_BYTES: usize = 63 * 1024;
const RECORDS_PER_WORKSPACE: usize = 128;

async fn compressed_records(h: &Harness, scope: WorkspaceScope) {
    let start = Timestamp::now().saturating_add_micros(-60_000_000);
    for _ in 0..RECORDS_PER_WORKSPACE {
        let body = serde_json::to_vec(&json!({
            "id": RunId::new_v7(), "start_time": start, "run_type": "chain",
            "name": "compressed", "session_name": "replay-memory",
            "inputs": {"payload": "x".repeat(PAYLOAD_BYTES)},
            "outputs": {"payload": "y".repeat(PAYLOAD_BYTES)},
        }))
        .unwrap();
        let compressed = gzip(&body);
        assert!(compressed.len() * 32 < body.len());
        h.ingest
            .create_run(
                RequestInfo {
                    scope,
                    ..h.info("/langsmith/runs", Some("application/json"), Some("gzip"))
                },
                chunked(&compressed),
            )
            .await
            .unwrap();
    }
}

fn reserved_bytes(ingest: &Ingest) -> usize {
    ingest.record_gauges();
    usize::try_from(
        metrics()
            .budget_reserved_bytes
            .get_or_create(&BudgetLabels { budget: "ingest" })
            .get(),
    )
    .unwrap()
}

async fn admitted_before_release(ingest: &Ingest) -> usize {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let admitted = usize::try_from(ingest.counters().accepted).unwrap();
        if admitted == 2 * RECORDS_PER_WORKSPACE || tokio::time::Instant::now() >= deadline {
            return admitted;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn inline_payload_rows(text: &str) -> (usize, bool) {
    let mut count = 0;
    let mut inline = true;
    for line in text.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        count += 1;
        for field in ["inputs", "outputs"] {
            inline &= row
                .get(field)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| value.len() >= PAYLOAD_BYTES);
            inline &= row
                .get(format!("{field}_ref"))
                .is_some_and(serde_json::Value::is_null);
        }
    }
    (count, inline)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn compressed_parallel_replays_charge_pending_batches_before_writer_admission() {
    let h = Harness::new().await;
    let tenant = h.pg.meta.ensure_local_tenant().await.unwrap();
    let other =
        h.pg.meta
            .workspaces()
            .create(tenant.organization.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other = other.scope();
    compressed_records(&h, h.scope).await;
    compressed_records(&h, other).await;

    let target = TestClickHouse::create().await;
    let blocked = target.hold_writer_budget().await;
    let replay = Ingest::start(
        IngestStores {
            storage: Arc::new(target.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: Arc::clone(&h.archive),
        },
        IngestConfig {
            buffer_bytes: 12 * MIB,
            buffer_wait: Duration::from_secs(60),
            ..IngestConfig::default()
        },
    );
    let replays: Vec<_> = [h.scope, other]
        .into_iter()
        .map(|scope| {
            let replay = replay.clone();
            tokio::spawn(async move {
                replay
                    .replay_workspace_into(scope.workspace_id(), ReplayMode::Fresh, true)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let admitted = admitted_before_release(&replay).await;
    let charged = reserved_bytes(&replay);
    let retained_payload = admitted * 2 * PAYLOAD_BYTES;
    drop(blocked);

    let mut written = 0;
    let mut failures = 0;
    let mut kinds = Vec::new();
    for task in replays {
        let report = tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .unwrap()
            .unwrap();
        written += report.written;
        failures += report.failed.values().sum::<usize>();
        kinds.push(report.failed.clone());
    }
    let released = reserved_bytes(&replay);
    let (rows, inline) = inline_payload_rows(&target.run_event_rows().await);
    replay.shutdown().await;
    target.drop().await;
    h.drop().await;

    eprintln!(
        "blocked: admitted={admitted}, charged={charged}, retained_payload={retained_payload}; released={released}, written={written}, failures={failures} {kinds:?}, rows={rows}"
    );
    assert!(
        admitted > 0,
        "the blocked writer must have pending decoded batches"
    );
    assert!(inline, "the fixture must retain both payloads inline");
    assert!(
        charged >= retained_payload,
        "pending decoded payloads escaped ingest accounting"
    );
    assert!(
        retained_payload <= 12 * MIB,
        "parallel workspaces exceeded their shared budget"
    );
    assert!(
        admitted < 2 * RECORDS_PER_WORKSPACE,
        "decoding must backpressure before every record is retained"
    );
    assert_eq!(
        released, 0,
        "completed writes must release their reservations"
    );
    assert_eq!(failures, 0);
    assert_eq!(written, 2 * RECORDS_PER_WORKSPACE);
    assert_eq!(rows, written);
}
