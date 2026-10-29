//! The periodic loops of the `worker` and `all` roles
//! (`docs/architecture.md` section 9).
//!
//! - **The lease reaper** requeues the jobs whose lease expired (with a
//!   backoff, or fails them once their attempts are spent), pass after
//!   pass while a pass fills its batch.
//! - **The queue depth** samples the queued and leased jobs into the
//!   `orrery_queue_jobs` gauges.
//!
//! Each loop runs on its own interval until [`Loops::stop`]; an error is
//! logged and the loop carries on at its next tick. Several processes may
//! run them at once: the reaper claims its rows with `FOR UPDATE SKIP
//! LOCKED` and the depth is a read. A tick cut short by the stop rolls
//! its transaction back.

use std::future::Future;
use std::time::Duration;

use orrery_queue::JobQueue;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// How often the loops run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LoopConfig {
    /// Between reaper runs.
    pub reap_interval: Duration,
    /// Between samples of the queue depth.
    pub depth_interval: Duration,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            reap_interval: Duration::from_secs(5),
            depth_interval: Duration::from_secs(15),
        }
    }
}

/// The running loops.
pub(crate) struct Loops {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Loops {
    /// Starts the loops over `queue`.
    pub(crate) fn start(queue: &JobQueue, config: LoopConfig) -> Self {
        let (stop, stopped) = watch::channel(false);
        let reaper = {
            let queue = queue.clone();
            every(config.reap_interval, stopped.clone(), move || {
                let queue = queue.clone();
                async move { reap(&queue).await }
            })
        };
        let depth = {
            let queue = queue.clone();
            every(config.depth_interval, stopped, move || {
                let queue = queue.clone();
                async move {
                    if let Err(err) = queue.record_depth().await {
                        tracing::warn!(error = %err, "sampling the queue depth failed");
                    }
                }
            })
        };
        Self {
            stop,
            tasks: vec![tokio::spawn(reaper), tokio::spawn(depth)],
        }
    }

    /// Stops the loops and waits for them.
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        for task in self.tasks {
            if let Err(err) = task.await {
                tracing::error!(error = %err, "a background loop failed");
            }
        }
    }
}

/// Runs `tick` every `interval` (the first at once) until `stop` is set
/// or its sender is gone.
async fn every<F, Fut>(interval: Duration, mut stop: watch::Receiver<bool>, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let ticked = tokio::select! {
            _ = stop.wait_for(|stop| *stop) => false,
            _ = timer.tick() => true,
        };
        if !ticked {
            return;
        }
        let finished = tokio::select! {
            _ = stop.wait_for(|stop| *stop) => false,
            () = tick() => true,
        };
        if !finished {
            return;
        }
    }
}

/// One reaper run: passes while a pass fills its batch.
async fn reap(queue: &JobQueue) {
    let batch = usize::try_from(queue.config().reap_batch).unwrap_or(usize::MAX);
    let mut total = 0_usize;
    loop {
        match queue.reap().await {
            Ok(reaped) => {
                total = total.saturating_add(reaped);
                if reaped < batch || batch == 0 {
                    break;
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "reaping expired leases failed");
                break;
            }
        }
    }
    if total > 0 {
        tracing::info!(jobs = total, "expired leases reaped");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use orrery_core::job::{JobKind, JobStatus};
    use orrery_meta::testing::TestDatabase;
    use orrery_queue::{Holder, LeaseRequest, NewJob, QueueConfig};

    use super::*;

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn the_reaper_requeues_expired_leases_until_stopped() {
        let db = TestDatabase::create().await;
        let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
        let tenant = db.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        let kind = JobKind::new(JobKind::CREDENTIAL_CHECK).unwrap();
        let enqueued = queue
            .enqueue(&scope, &[NewJob::new(kind.clone(), "reap-me")])
            .await
            .unwrap();
        let id = enqueued.first().unwrap().id;
        let request = LeaseRequest {
            holder: Holder::new("token", "w1").unwrap(),
            kinds: vec![kind],
            max_jobs: 1,
            lease_for: Duration::from_secs(60),
            wait: Duration::ZERO,
        };
        assert_eq!(queue.lease(&request).await.unwrap().len(), 1);
        queue.expire_lease(id).await;

        let loops = Loops::start(
            &queue,
            LoopConfig {
                reap_interval: Duration::from_millis(50),
                depth_interval: Duration::from_millis(50),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let job = queue.get(&scope, id).await.unwrap().unwrap();
            if job.status == JobStatus::Queued {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the expired lease was not reaped"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = Instant::now();
        loops.stop().await;
        assert!(started.elapsed() < Duration::from_secs(2));
        db.drop().await;
    }
}
