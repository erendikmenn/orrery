//! QUE-023: seeded operation sequences against an independent state model.
//! Real Postgres is the system under test; no production transition helper
//! computes expected states. Time control moves only this test's job rows.
//! Compaction (QUE-026, ADR 0033) is one of the operations: a compacted job
//! refuses every transition, keeps its identity, and its sequence goes on
//! with a fresh key.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

use std::time::Duration;

use orrery_core::ids::{CredentialId, JobId};
use orrery_core::job::{JobKey, JobKind, RateLimit};
use orrery_core::time::Timestamp;
use orrery_meta::testing::TestDatabase;
use orrery_queue::{
    Failure, Fence, Holder, JobQueue, LeaseRequest, NewJob, QueueConfig, QueueError,
};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Queued,
    Leased,
    Failed,
    Cancelled,
    Succeeded,
}

impl State {
    const fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Leased => "leased",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Succeeded => "succeeded",
        }
    }
}

// Reproducible operation diversity without adding a dependency or relying on
// process-global randomness. The seed and step are included in every mismatch.
fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_queue_sequences_preserve_state_keys_and_reservations() {
    let db = TestDatabase::create().await;
    let tenant = db.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let q = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
    let mut operations_seen = [0; 9];
    let mut compactions = 0;
    // Every terminal job of the database is this test's current one.
    let horizon = Timestamp::parse("2100-01-01T00:00:00Z").unwrap();
    for seed in 1..=12 {
        let mut random = seed;
        let kind = JobKind::new(&format!("model_{seed}")).unwrap();
        let job = |generation: u32| {
            let mut new = NewJob::new(kind.clone(), format!("sequence-{seed}-{generation}"));
            new.max_attempts = 2;
            new.estimated_units = 1;
            new.rate_limits = vec![RateLimit::requests(CredentialId::new_v7(), 1_000_000)];
            new
        };
        let mut generation = 0;
        let mut id = q.enqueue(&scope, &[job(generation)]).await.unwrap()[0].id;
        let request = LeaseRequest {
            holder: Holder::new("model-token", "worker").unwrap(),
            kinds: vec![kind.clone()],
            max_jobs: 1,
            lease_for: Duration::from_secs(600),
            wait: Duration::ZERO,
        };
        let mut state = State::Queued;
        let mut attempts = 0;
        let mut max_attempts = 2;
        let mut keys: Vec<JobKey> = Vec::new();
        for step in 0..96 {
            let operation = usize::try_from(next(&mut random) % 9).unwrap();
            operations_seen[operation] += 1;
            let before = q.get(&scope, id).await.unwrap().unwrap();
            let fence = Fence {
                job_id: id,
                holder: request.holder.clone(),
                attempt: attempts.max(1),
            };
            let mut refused = false;
            match operation {
                0 => {
                    if state == State::Queued {
                        q.make_eligible(id).await;
                    }
                    let leased = q.lease(&request).await.unwrap();
                    if state == State::Queued {
                        assert_eq!(leased.len(), 1, "seed={seed} step={step}");
                        assert_eq!(leased[0].job.id, id);
                        attempts += 1;
                        state = State::Leased;
                        keys.push(leased.into_iter().next().unwrap().key);
                    } else {
                        assert!(leased.is_empty(), "seed={seed} step={step}");
                        refused = true;
                    }
                }
                1 => {
                    let result = q.heartbeat(&fence, Duration::from_secs(600)).await;
                    if state == State::Leased {
                        assert!(result.is_ok());
                    } else {
                        assert!(matches!(result, Err(QueueError::LeaseLost)));
                        refused = true;
                    }
                }
                2 | 3 => {
                    let retryable = operation == 2;
                    let result = q
                        .fail(
                            &fence,
                            &Failure {
                                error: "model failure".to_owned(),
                                retryable,
                                retry_after: None,
                            },
                        )
                        .await;
                    if state == State::Leased {
                        result.unwrap();
                        state = if retryable && attempts < max_attempts {
                            State::Queued
                        } else {
                            State::Failed
                        };
                    } else {
                        assert!(matches!(result, Err(QueueError::LeaseLost)));
                        refused = true;
                    }
                }
                4 => {
                    let result = q.cancel(&scope, id).await;
                    if matches!(state, State::Queued | State::Leased) {
                        result.unwrap();
                        state = State::Cancelled;
                    } else {
                        assert!(matches!(result, Err(QueueError::Conflict(_))));
                        refused = true;
                    }
                }
                5 => {
                    let result = q.retry(&scope, id).await;
                    if matches!(state, State::Failed | State::Cancelled) {
                        result.unwrap();
                        state = State::Queued;
                        max_attempts = attempts + 3;
                    } else {
                        assert!(matches!(result, Err(QueueError::Conflict(_))));
                        refused = true;
                    }
                }
                6 => {
                    if state == State::Leased {
                        q.expire_lease(id).await;
                        assert_eq!(q.reap().await.unwrap(), 1);
                        state = if attempts < max_attempts {
                            State::Queued
                        } else {
                            State::Failed
                        };
                    } else {
                        assert_eq!(q.reap().await.unwrap(), 0);
                        refused = true;
                    }
                }
                8 => {
                    let compacted = q.compact_before(horizon, 500).await.unwrap();
                    if matches!(state, State::Failed | State::Cancelled) {
                        assert_eq!(compacted, 1, "seed={seed} step={step}");
                        assert_compacted(&q, &scope, &request, &fence, &keys, id, &job(generation))
                            .await;
                        compactions += 1;
                        // The sequence goes on with a fresh key.
                        generation += 1;
                        id = q.enqueue(&scope, &[job(generation)]).await.unwrap()[0].id;
                        state = State::Queued;
                        attempts = 0;
                        max_attempts = 2;
                        keys.clear();
                    } else {
                        assert_eq!(compacted, 0, "seed={seed} step={step}");
                        refused = true;
                    }
                }
                _ => {
                    let wrong = Fence {
                        holder: Holder::new("model-token", "another-worker").unwrap(),
                        ..fence
                    };
                    assert!(matches!(
                        q.complete(&wrong, &json!({"wrong": true})).await,
                        Err(QueueError::LeaseLost)
                    ));
                    refused = true;
                }
            }
            let stored = q.get(&scope, id).await.unwrap().unwrap();
            assert_eq!(
                stored.status.as_str(),
                state.name(),
                "seed={seed} step={step}"
            );
            assert_eq!(stored.attempts, attempts, "seed={seed} step={step}");
            assert_eq!(stored.max_attempts, max_attempts);
            if refused {
                assert_eq!(
                    stored, before,
                    "refused transition changed state: seed={seed} step={step}"
                );
            }
            let (has_hash, reserved, has_holder, has_expiry): (bool, bool, bool, bool) = sqlx::query_as(
                "SELECT lease_key_sha256 IS NOT NULL, lease_reserved, locked_by IS NOT NULL, locked_until IS NOT NULL FROM jobs WHERE id = $1"
            ).bind(id.as_uuid()).fetch_one(db.meta.pool()).await.unwrap();
            assert_eq!(
                (has_hash, reserved, has_holder, has_expiry),
                (
                    state == State::Leased,
                    state == State::Leased,
                    state == State::Leased,
                    state == State::Leased
                ),
                "seed={seed} step={step}"
            );
            for (index, key) in keys.iter().enumerate() {
                let access = q.job_access(key, Some("model-token")).await.unwrap();
                assert_eq!(
                    access.is_some(),
                    state == State::Leased && index + 1 == keys.len(),
                    "stale key: seed={seed} step={step}"
                );
            }
        }
        // Finish each sequence through the success edge; then assert terminal
        // refusal preserves the entire stored row, not just its status.
        if matches!(state, State::Failed | State::Cancelled) {
            q.retry(&scope, id).await.unwrap();
            state = State::Queued;
        }
        if state == State::Queued {
            q.make_eligible(id).await;
            let leased = q.lease(&request).await.unwrap();
            assert_eq!(leased.len(), 1);
            attempts += 1;
        }
        let fence = Fence {
            job_id: id,
            holder: request.holder.clone(),
            attempt: attempts,
        };
        let result = json!({"seed": seed});
        let completed = q.complete(&fence, &result).await.unwrap();
        state = State::Succeeded;
        assert_eq!(completed.status.as_str(), state.name());
        assert_eq!(completed.result, Some(result));
        assert!(!q.holds_reservation(id).await);
        assert!(matches!(
            q.complete(&fence, &json!({"late": true})).await,
            Err(QueueError::LeaseLost)
        ));
        assert!(matches!(
            q.retry(&scope, id).await,
            Err(QueueError::Conflict(_))
        ));
        assert!(matches!(
            q.cancel(&scope, id).await,
            Err(QueueError::Conflict(_))
        ));
        assert_eq!(q.get(&scope, id).await.unwrap().unwrap(), completed);
        // A succeeded job is compacted like the others.
        assert_eq!(q.compact_before(horizon, 500).await.unwrap(), 1);
        assert_compacted(&q, &scope, &request, &fence, &keys, id, &job(generation)).await;
    }
    assert!(operations_seen.iter().all(|count| *count > 100));
    assert!(compactions > 0);
    db.drop().await;
}

/// A compacted job: its detail is gone (404), retry is 409, cancel and a
/// heartbeat find no job, its keys are dead, nothing leases, and
/// enqueueing its key again returns its id without creating a job.
async fn assert_compacted(
    q: &JobQueue,
    scope: &orrery_core::ids::WorkspaceScope,
    request: &LeaseRequest,
    fence: &Fence,
    keys: &[JobKey],
    id: JobId,
    new: &NewJob,
) {
    assert!(q.get(scope, id).await.unwrap().is_none());
    assert!(matches!(
        q.retry(scope, id).await,
        Err(QueueError::Conflict(_))
    ));
    assert!(matches!(
        q.cancel(scope, id).await,
        Err(QueueError::NotFound)
    ));
    assert!(matches!(
        q.heartbeat(fence, Duration::from_secs(600)).await,
        Err(QueueError::NotFound)
    ));
    for key in keys {
        assert!(
            q.job_access(key, Some("model-token"))
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(q.lease(request).await.unwrap().is_empty());
    let again = q.enqueue(scope, std::slice::from_ref(new)).await.unwrap();
    assert_eq!((again[0].id, again[0].created), (id, false));
    assert!(q.get(scope, id).await.unwrap().is_none());
}
