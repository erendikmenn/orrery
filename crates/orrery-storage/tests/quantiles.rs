//! Portable quantile boundary vectors, heavy tails and physical merge order.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{TestDb, event, identity, project};
use orrery_core::ids::{RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{EventKind, RunFields};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_core::time::Timestamp;
use orrery_storage::{Storage, WriteBatch};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn quantile_vectors_survive_reversed_parts_and_compaction() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/quantile-sampling-v1.json"
    ))
    .unwrap();
    let scope = WorkspaceScope::new(WorkspaceId::from_uuid(Uuid::from_u128(1)));
    let trace = TraceId::from_uuid(Uuid::from_u128(2));
    let base = Timestamp::from_micros(fixture["start_micros"].as_i64().unwrap());
    let events: Vec<_> = (0_u32..8193)
        .map(|i| {
            let start = base.saturating_add_micros(i64::from(i));
            let latency = if i % 997 == 0 {
                1_000_000_000
            } else {
                i64::from(i) + 1
            };
            let end = start.saturating_add_micros(latency * 1000);
            event(
                identity(
                    scope,
                    trace,
                    RunId::from_uuid(Uuid::from_u128(u128::from(i) + 3)),
                    start,
                ),
                EventKind::End,
                u64::from(i) + 1,
                end,
                RunFields {
                    end_time: Some(end),
                    first_token_time: Some(start.saturating_add_micros(i64::from(i % 101) * 1000)),
                    ..RunFields::default()
                },
            )
        })
        .collect();
    for reverse in [false, true] {
        let db = TestDb::new().await;
        let mut ordered = events.clone();
        if reverse {
            ordered.reverse();
        }
        for chunk in ordered.chunks(2048) {
            db.storage
                .write(WriteBatch::of_events(scope, chunk.to_vec()))
                .await
                .unwrap();
        }
        for compact in [false, true] {
            if compact {
                db.raw
                    .query_raw("OPTIMIZE TABLE run_events FINAL")
                    .execute()
                    .await
                    .unwrap();
            }
            for row in fixture["vectors"].as_array().unwrap() {
                let n = row["n"].as_u64().unwrap();
                let query = StatsQuery {
                    from: base,
                    to: base.saturating_add_micros(i64::try_from(n).unwrap()),
                    interval: StatsInterval::OneHour,
                    root_only: true,
                };
                let stats = db
                    .storage
                    .project_stats(&scope, project(), &query)
                    .await
                    .unwrap();
                assert_eq!(stats.totals.run_count, n);
                for (got, expected) in [
                    (
                        stats.totals.latency_p50_ms,
                        row["latency_ms"]["p50"].as_f64().unwrap(),
                    ),
                    (
                        stats.totals.latency_p99_ms,
                        row["latency_ms"]["p99"].as_f64().unwrap(),
                    ),
                    (
                        stats.totals.first_token_p50_ms,
                        row["first_token_ms"]["p50"].as_f64().unwrap(),
                    ),
                ] {
                    assert!(
                        (got.unwrap() - expected).abs() < 1e-6,
                        "n={n} reverse={reverse} compact={compact}: {got:?} != {expected}"
                    );
                }
                assert_eq!(stats.buckets[0].latency_p99_ms, stats.totals.latency_p99_ms);
            }
        }
        db.drop().await;
    }
}
