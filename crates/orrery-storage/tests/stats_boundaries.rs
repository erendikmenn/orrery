//! Dense UTC buckets across the Unix epoch, all supported intervals.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{TestDb, event, identity, project, scope};
use orrery_core::ids::{ProjectId, RunId, TraceId};
use orrery_core::run::{EventKind, RunFields};
use orrery_core::stats::{StatsBucket, StatsInterval, StatsQuery};
use orrery_core::time::Timestamp;
use orrery_storage::{Storage, WriteBatch};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dense_buckets_clip_edges_and_floor_negative_microseconds() {
    let db = TestDb::new().await;
    for interval in StatsInterval::ALL {
        let scope = scope();
        let width = interval.micros();
        let events = [-width, -width + 1, -1, 0, width, width + 1].map(|micros| {
            let start = Timestamp::from_micros(micros);
            event(
                identity(scope, TraceId::new_v7(), RunId::new_v7(), start),
                EventKind::Start,
                1,
                start,
                RunFields::default(),
            )
        });
        db.storage
            .write(WriteBatch::of_events(scope, events.to_vec()))
            .await
            .unwrap();
        let query = StatsQuery {
            from: Timestamp::from_micros(-width + 1),
            to: Timestamp::from_micros(width + 1),
            interval,
            root_only: true,
        };
        let result = db
            .storage
            .project_stats(&scope, project(), &query)
            .await
            .unwrap();
        assert_eq!(result.totals.run_count, 4, "{interval}");
        assert_eq!(result.buckets.len(), 3);
        for (i, (start, count)) in [(-width, 2), (0, 1), (width, 1)].into_iter().enumerate() {
            let mut expected = StatsBucket::empty(Timestamp::from_micros(start));
            expected.run_count = count;
            expected.error_rate = Some(0.0);
            assert_eq!(result.buckets[i], expected, "{interval}");
        }
        let empty = db
            .storage
            .project_stats(&scope, ProjectId::new_v7(), &query)
            .await
            .unwrap();
        assert_eq!(empty.totals, StatsBucket::empty(query.from));
        assert_eq!(
            empty.buckets,
            [-width, 0, width].map(|n| StatsBucket::empty(Timestamp::from_micros(n)))
        );
    }
    db.drop().await;
}
