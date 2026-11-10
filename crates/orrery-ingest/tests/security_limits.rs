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
        objects: 0,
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

#[tokio::test]
async fn lim010_lowered_idle_and_total_deadlines_release_reservations() {
    check_body_deadline(Duration::from_millis(30), Duration::from_millis(120), true).await;
    check_body_deadline(Duration::from_millis(30), Duration::from_millis(120), false).await;
}

#[tokio::test]
#[ignore = "wall clock default 30/120/300 seconds: just security limits"]
async fn lim010_default_idle_total_and_example_deadlines_release_reservations() {
    // Independent requests run together; none holds more than 1 MiB.
    tokio::join!(
        check_body_deadline(Duration::from_secs(30), Duration::from_secs(120), true),
        check_body_deadline(Duration::from_secs(30), Duration::from_secs(120), false),
        check_body_deadline(Duration::from_secs(30), Duration::from_secs(300), false),
    );
}

#[allow(clippy::unwrap_used)]
async fn check_body_deadline(idle: Duration, total: Duration, stall: bool) {
    use bytes::Bytes;
    use futures_util::{StreamExt as _, stream};
    use orrery_ingest::body::{BodyLimits, read_raw};
    let budget = MemoryBudget::new(1 << 20, Duration::from_millis(10));
    let mut reservation = budget.reservation();
    let stream = stream::unfold(0, move |i| async move {
        if i > 0 {
            tokio::time::sleep(if stall { idle * 2 } else { idle / 4 }).await;
        }
        Some((Ok::<_, std::io::Error>(Bytes::from_static(b" ")), i + 1))
    });
    let limits = BodyLimits {
        idle_timeout: idle,
        read_timeout: total,
        ..BodyLimits::default()
    };
    let start = Instant::now();
    assert!(matches!(
        read_raw(stream.boxed(), None, limits, &mut reservation).await,
        Err(IngestError::BodyStalled)
    ));
    assert!(start.elapsed() >= if stall { idle } else { total });
    drop(reservation);
    assert_eq!(budget.available(), 1 << 20);
    // A complete body on the allowed side still succeeds after the rejection.
    let mut reservation = budget.reservation();
    let complete = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"{}"))]);
    assert_eq!(
        read_raw(complete, None, limits, &mut reservation)
            .await
            .unwrap(),
        b"{}"[..]
    );
}

#[test]
#[allow(clippy::disallowed_methods)] // Synthetic workspace for a pure bounded queue.
fn lim022_deferred_event_exact_bytes_and_one_over_default_and_lowered() {
    use orrery_core::ids::{EventId, RequestId, WorkspaceScope};
    use orrery_core::run::{EventKind, EventSource, Payload, RunEvent, RunFields, RunIdentity};
    use orrery_ingest::deferred::{DEFER_WINDOW, DeferredEvent, DeferredQueue};
    assert_eq!(DEFER_WINDOW, Duration::from_secs(60));
    for max_bytes in [64 << 20, 4096] {
        let workspace_id = WorkspaceId::new_v7();
        let scope = WorkspaceScope::new(workspace_id);
        let request_id = RequestId::new_v7();
        let event = DeferredEvent {
            scope,
            event: RunEvent {
                identity: RunIdentity {
                    workspace_id,
                    project_id: ProjectId::new_v7(),
                    trace_id: TraceId::new_v7(),
                    run_id: RunId::new_v7(),
                    start_time: Timestamp::now(),
                },
                event_id: EventId::derive(request_id, 0),
                request_id,
                seq: 1,
                event_time: Timestamp::now(),
                received_at: Timestamp::now(),
                kind: EventKind::End,
                source: EventSource::Langsmith,
                fields: RunFields {
                    outputs: Some(Payload::inline("a".repeat(max_bytes - 640))),
                    ..RunFields::default()
                },
            },
            attachments: vec![],
        };
        assert_eq!(event.bytes(), max_bytes);
        let queue = DeferredQueue::new(max_bytes);
        assert!(queue.push(vec![event.clone()]).is_empty());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.push(vec![event.clone()]).len(), 1);
        assert_eq!(
            queue.len(),
            1,
            "overflow cannot replace an already deferred event"
        );
        assert_eq!(queue.take()[0].event, event.event);
        let mut over = event.clone();
        over.event.fields.outputs = Some(Payload::inline("a".repeat(max_bytes - 639)));
        assert_eq!(over.bytes(), max_bytes + 1);
        assert_eq!(queue.push(vec![over]).len(), 1);
        assert!(queue.is_empty());
        assert!(queue.push(vec![event]).is_empty());
    }
}
