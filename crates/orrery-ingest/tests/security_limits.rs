//! Exact limits below the HTTP clock and transport boundary.
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceId};
use orrery_core::time::Timestamp;
use orrery_ingest::budget::MemoryBudget;
use orrery_ingest::error::IngestError;
use orrery_ingest::feedback::StartWindow;
use orrery_ingest::resolve::identities::{CachedIdentity, IdentityCache};
use orrery_ingest::shape::Shape;
use std::time::{Duration, Instant};

#[tokio::test]
async fn lim006_007_charge_boundaries_waits_and_release() {
    for bytes in [1 << 20, 2 << 20] {
        for wait in [Duration::from_millis(5), Duration::from_millis(20)] {
            let budget = MemoryBudget::new(bytes, wait);
            let mut held = budget.reservation();
            held.ensure(bytes).await.unwrap();
            assert_eq!(budget.available(), 0);
            let mut other = budget.reservation();
            let start = Instant::now();
            assert!(matches!(
                other.ensure(1).await,
                Err(IngestError::Overloaded)
            ));
            assert!(start.elapsed() >= wait);
            assert_eq!(other.reserved(), 0);
            assert_eq!(budget.available(), 0);
            drop(held);
            assert_eq!(budget.available(), bytes);
            assert!(
                matches!(other.ensure(bytes + 1).await, Err(IngestError::BodyTooLarge { limit }) if limit == bytes)
            );
            assert_eq!(
                budget.available(),
                bytes,
                "rejected reservation holds nothing"
            );
            other.ensure(bytes).await.unwrap();
            drop(other);
            assert_eq!(budget.available(), bytes);
        }
    }
    // Independent contract charges: operations 3072 bytes, values 128/256.
    let shape = Shape {
        operations: 1,
        values: 1,
    };
    assert_eq!(shape.memory(128), 3_200);
    assert_eq!(shape.memory(256), 3_328);
}

#[test]
fn lim013_received_time_window_inclusive_and_lowerable() {
    let received = Timestamp::from_micros(2_000_000_000_000_000);
    for (age, ahead) in [(400 * 86400, 86400), (86400, 3600)] {
        let window = StartWindow {
            max_age: Duration::from_secs(age),
            max_ahead: Duration::from_secs(ahead),
        };
        let lower = received.saturating_sub(Duration::from_secs(age));
        let upper = received.saturating_add(Duration::from_secs(ahead));
        assert!(window.contains(received, lower));
        assert!(window.contains(received, upper));
        assert!(!window.contains(received, lower.saturating_add_micros(-1)));
        assert!(!window.contains(received, upper.saturating_add_micros(1)));
    }
}

#[test]
fn lim021_identity_cache_default_and_lowered_eviction() {
    for capacity in [262_144, 64] {
        let cache = IdentityCache::new(capacity);
        let workspace = WorkspaceId::new_v7();
        let identity = CachedIdentity {
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            start_time: Timestamp::from_micros(1),
            has_start: true,
        };
        // UUIDs deliberately spread over all sixteen shards; no probabilistic eviction assertion.
        for number in 0..capacity {
            cache.insert(
                workspace,
                RunId::from_uuid(uuid::Uuid::from_u128(number as u128)),
                identity,
            );
        }
        let newest = RunId::from_uuid(uuid::Uuid::from_u128((capacity - 1) as u128));
        assert_eq!(cache.get(workspace, newest), Some(identity));
        cache.insert(
            workspace,
            RunId::from_uuid(uuid::Uuid::from_u128(capacity as u128)),
            identity,
        );
        assert!(
            cache
                .get(workspace, RunId::from_uuid(uuid::Uuid::nil()))
                .is_none()
        );
        assert_eq!(cache.get(workspace, newest), Some(identity));
    }
}
