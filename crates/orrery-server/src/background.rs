//! The periodic loops of the `worker` and `all` roles
//! (`docs/architecture.md` section 9).
//!
//! - **The rule scheduler** (`orrery_eval::Scheduler`) scans the
//!   enabled evaluator rules' new runs and backfills and enqueues their
//!   jobs, while this process holds the scheduler lock (one leader at a
//!   time; the others retry the lock).
//! - **The lease reaper** requeues the jobs whose lease expired (with a
//!   backoff, or fails them once their attempts are spent), pass after
//!   pass while a pass fills its batch.
//! - **The queue depth** samples the queued and leased jobs into the
//!   `orrery_queue_jobs` gauges.
//! - **The orphaned-blob sweep** deletes run attachments and example blobs
//!   older than the grace period that neither the trace store nor the
//!   metadata store points to: what crashed writes left
//!   (`orrery_blob::orphans`). A lookup that fails deletes nothing.
//! - **The job compactor** removes terminal job detail past the retention
//!   period, keeping receipts (ADR 0023), hourly and in one process at a
//!   time: the process that takes the compactor lock keeps it between its
//!   runs and leads every run while it lives, and the others skip theirs,
//!   so the runs of all processes stay one an hour. Every run is logged
//!   and counted by outcome; a held run (compaction disabled) still
//!   samples the backlog.
//!
//! - **The trace deletion passes** remove what deleted traces occupy
//!   (`orrery_api::deletion`), and **the reconcile** re-applies erasure
//!   markers and tombstones at start and hourly ([`crate::reconcile`]).
//!
//! Each loop runs on its own interval until [`Loops::stop`]; an error is
//! logged and the loop carries on at its next tick. Several processes may
//! run them at once: the reaper claims its rows with `FOR UPDATE SKIP
//! LOCKED` and the depth is a read. A tick cut short by the stop rolls
//! its transaction back.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use orrery_blob::BlobStore;
use orrery_blob::orphans::{self, OrphanKind};
use orrery_core::ids::{ExampleId, RunId, WorkspaceId, WorkspaceScope};
use orrery_core::metrics::{KindLabels, metrics};
use orrery_core::time::Timestamp;
use orrery_meta::{JOB_COMPACTOR_LOCK, LeaderLock, MetaStore};
use orrery_queue::{CompactionOutcome, CompactionReport, JobQueue};
use orrery_storage::Storage;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// How long one hourly compactor run may keep draining the backlog.
const COMPACTION_BUDGET: Duration = Duration::from_secs(30 * 60);

/// Between trace deletion passes.
const DELETION_INTERVAL: Duration = Duration::from_secs(30);

/// How often the loops run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LoopConfig {
    /// Between reaper runs.
    pub reap_interval: Duration,
    /// Between samples of the queue depth.
    pub depth_interval: Duration,
    /// Between orphaned-blob sweeps.
    pub sweep_interval: Duration,
    /// How old an unreferenced blob must be before the sweep deletes it:
    /// far longer than any write takes.
    pub orphan_grace: Duration,
    /// Between job compactor runs.
    pub compaction_interval: Duration,
    /// Terminal detail retention, and whether this process compacts it
    /// (false holds it; ADR 0033).
    pub job_retention: Duration,
    pub job_compaction_enabled: bool,
    /// When a record's redacted values are scrubbed from the archive.
    pub archive_scrub_after: Duration,
    /// The limits archived bodies were accepted under.
    pub archive_body_limits: orrery_ingest::body::BodyLimits,
    /// The rule scheduler's tuning.
    pub scheduler: orrery_eval::SchedulerConfig,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            reap_interval: Duration::from_secs(5),
            depth_interval: Duration::from_secs(15),
            sweep_interval: Duration::from_secs(3_600),
            orphan_grace: Duration::from_secs(24 * 3_600),
            scheduler: orrery_eval::SchedulerConfig::default(),
            compaction_interval: Duration::from_secs(3_600),
            job_retention: Duration::from_secs(30 * 86400),
            job_compaction_enabled: false,
            archive_scrub_after: Duration::from_secs(7 * 86400),
            archive_body_limits: orrery_ingest::body::BodyLimits::default(),
        }
    }
}

/// The stores the orphaned-blob sweep reads and deletes from.
#[derive(Clone)]
pub(crate) struct Stores {
    pub storage: Arc<dyn Storage>,
    pub meta: MetaStore,
    pub blob: BlobStore,
}

/// Blobs looked up together.
const SWEEP_BATCH: usize = 500;

/// The running loops.
pub(crate) struct Loops {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Loops {
    /// Starts the loops over `queue` and `stores`.
    pub(crate) fn start(queue: &JobQueue, stores: Stores, config: &LoopConfig) -> Self {
        let config = *config;
        tracing::info!(
            retention_days = config.job_retention.as_secs_f64() / 86_400.0,
            compaction_enabled = config.job_compaction_enabled,
            "terminal job detail retention"
        );
        let (stop, stopped) = watch::channel(false);
        let scheduler = orrery_eval::Scheduler::new(
            stores.meta.clone(),
            queue.clone(),
            Arc::clone(&stores.storage),
            config.scheduler,
        );
        let runner = {
            let runner =
                orrery_eval::runner::ExperimentRunner::new(stores.meta.clone(), queue.clone());
            every(Duration::from_secs(2), stopped.clone(), move || {
                let runner = runner.clone();
                async move {
                    if let Err(error) = runner.tick().await {
                        tracing::warn!(error = %error, "experiment runner tick failed");
                    }
                }
            })
        };
        let compactor = {
            let queue = queue.clone();
            let meta = stores.meta.clone();
            let leader = Arc::new(tokio::sync::Mutex::new(None));
            let ticks = {
                let leader = Arc::clone(&leader);
                every(config.compaction_interval, stopped.clone(), move || {
                    let queue = queue.clone();
                    let meta = meta.clone();
                    let leader = Arc::clone(&leader);
                    async move {
                        compact(&queue, &meta, &config, &mut *leader.lock().await).await;
                    }
                })
            };
            async move {
                ticks.await;
                if let Some(lock) = leader.lock().await.take() {
                    lock.release().await;
                }
            }
        };
        let stores_deletion = stores.clone();
        let sweeper = {
            let grace = config.orphan_grace;
            every(config.sweep_interval, stopped.clone(), move || {
                let stores = stores.clone();
                async move {
                    let micros = i64::try_from(grace.as_micros()).unwrap_or(i64::MAX);
                    sweep(&stores, Timestamp::now().saturating_add_micros(-micros)).await;
                }
            })
        };
        let deleter = deletion_loop(queue, &stores_deletion, stopped.clone());
        let reconciler = reconcile_loop(&stores_deletion, stopped.clone());
        let scrubber = scrub_loop(
            &stores_deletion,
            config.archive_scrub_after,
            config.archive_body_limits,
            stopped.clone(),
        );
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
        let scheduler = scheduler.run(stop.subscribe());
        Self {
            stop,
            tasks: vec![
                tokio::spawn(runner),
                tokio::spawn(reaper),
                tokio::spawn(depth),
                tokio::spawn(compactor),
                tokio::spawn(sweeper),
                tokio::spawn(deleter),
                tokio::spawn(reconciler),
                tokio::spawn(scrubber),
                tokio::spawn(scheduler),
            ],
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

/// The trace deletion passes (`orrery_api::deletion`).
fn deletion_loop(
    queue: &JobQueue,
    stores: &Stores,
    stopped: watch::Receiver<bool>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let stores = orrery_api::deletion::DeletionStores {
        storage: Arc::clone(&stores.storage),
        meta: stores.meta.clone(),
        blob: stores.blob.clone(),
        queue: queue.clone(),
    };
    every(DELETION_INTERVAL, stopped, move || {
        let stores = stores.clone();
        async move {
            orrery_api::deletion::run_due(&stores, orrery_api::deletion::DeletionConfig::default())
                .await;
        }
    })
}

/// The reconcile of tombstones and erasure markers: at start, then hourly
/// (ADR 0034).
fn reconcile_loop(
    stores: &Stores,
    stopped: watch::Receiver<bool>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let stores = stores.clone();
    every(crate::reconcile::RECONCILE_INTERVAL, stopped, move || {
        let stores = stores.clone();
        async move {
            match crate::reconcile::reconcile(&stores.meta, &stores.storage, &stores.blob).await {
                Ok(report) if report != crate::reconcile::ReconcileReport::default() => {
                    tracing::warn!(?report, "the reconcile re-applied deletions");
                }
                Ok(_) => {}
                Err(err) => tracing::warn!(error = %err, "the reconcile failed"),
            }
        }
    })
}

/// The daily archive scrub (ADR 0034).
fn scrub_loop(
    stores: &Stores,
    after: Duration,
    limits: orrery_ingest::body::BodyLimits,
    stopped: watch::Receiver<bool>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let stores = stores.clone();
    every(crate::scrub::SCRUB_INTERVAL, stopped, move || {
        let stores = stores.clone();
        async move {
            match crate::scrub::scrub_archive(&stores.meta, &stores.blob, after, limits).await {
                Ok(report) => tracing::info!(?report, "archive scrub finished"),
                Err(err) => tracing::warn!(error = %err, "the archive scrub failed"),
            }
        }
    })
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

/// One compactor run, when this process leads the compactor: compacts
/// (or, held, samples the backlog), logs and records the run. Leading is
/// holding the compactor lock in `leader`, which this keeps between runs:
/// the leader runs every run of its own hourly timer while it lives, and
/// no other process starts a run between them, so a run's 30 minutes stay
/// the most of each hour compaction takes. A leader whose lock connection
/// failed takes the lock again or stops leading. `None` when another
/// process leads; this process then reports no backlog, so the maximum
/// across processes is the leader's.
pub(crate) async fn compact(
    queue: &JobQueue,
    meta: &MetaStore,
    config: &LoopConfig,
    leader: &mut Option<LeaderLock>,
) -> Option<CompactionReport> {
    let leads = match leader.as_mut() {
        Some(lock) => lock.check().await,
        None => false,
    };
    if !leads {
        if leader.take().is_some() {
            tracing::warn!("the job compactor lost its lock; another process may lead now");
        }
        match LeaderLock::try_acquire(meta.pool(), JOB_COMPACTOR_LOCK).await {
            Ok(Some(lock)) => {
                tracing::info!("this process leads the job compactor");
                *leader = Some(lock);
            }
            Ok(None) => {
                metrics().queue_compaction_backlog.set(0);
                return None;
            }
            Err(error) => {
                let report = CompactionReport::failed(error.into());
                report.record();
                log_run(&report);
                return Some(report);
            }
        }
    }
    let report = if config.job_compaction_enabled {
        queue
            .compact_backlog(config.job_retention, COMPACTION_BUDGET)
            .await
    } else {
        queue.hold_compaction(config.job_retention).await
    };
    log_run(&report);
    Some(report)
}

/// Logs a compactor run.
fn log_run(report: &CompactionReport) {
    let cutoff = report.cutoff.map(|cutoff| cutoff.to_string());
    let duration_ms = u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX);
    if let Some(error) = &report.error {
        tracing::warn!(
            outcome = report.outcome.as_str(),
            cutoff,
            compacted = report.compacted,
            duration_ms,
            backlog = report.backlog,
            error = %error,
            "job compactor run failed"
        );
    } else if report.outcome == CompactionOutcome::Held {
        tracing::info!(
            outcome = report.outcome.as_str(),
            cutoff,
            duration_ms,
            backlog = report.backlog,
            "job compactor run held"
        );
    } else {
        tracing::info!(
            outcome = report.outcome.as_str(),
            cutoff,
            compacted = report.compacted,
            duration_ms,
            backlog = report.backlog,
            "job compactor run"
        );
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

/// One sweep: deletes the unreferenced blobs of both kinds last
/// modified before `before`; how many it deleted.
pub(crate) async fn sweep(stores: &Stores, before: Timestamp) -> usize {
    let mut total = 0;
    for kind in OrphanKind::ALL {
        let mut stale = stores.blob.stale_blobs(kind, before);
        let mut batch = Vec::with_capacity(SWEEP_BATCH);
        let mut deleted = 0;
        while let Some(key) = stale.next().await {
            match key {
                Ok(key) => batch.push(key),
                Err(err) => {
                    tracing::warn!(error = %err, kind = kind.as_str(), "listing blobs failed");
                    break;
                }
            }
            if batch.len() >= SWEEP_BATCH {
                deleted += sweep_batch(stores, kind, std::mem::take(&mut batch)).await;
            }
        }
        deleted += sweep_batch(stores, kind, batch).await;
        if deleted > 0 {
            metrics()
                .blob_orphans_deleted
                .get_or_create(&KindLabels {
                    kind: kind.as_str(),
                })
                .inc_by(u64::try_from(deleted).unwrap_or(u64::MAX));
            tracing::info!(kind = kind.as_str(), deleted, "orphaned blobs deleted");
        }
        total += deleted;
    }
    total
}

/// The scope of a workspace named by a blob key of this deployment's own
/// store: the sweep acts for every workspace.
#[allow(clippy::disallowed_methods)]
const fn scope_of(workspace: WorkspaceId) -> WorkspaceScope {
    WorkspaceScope::new(workspace)
}

/// Looks `keys` up per workspace and deletes the unreferenced ones.
async fn sweep_batch(stores: &Stores, kind: OrphanKind, keys: Vec<String>) -> usize {
    let mut doomed: Vec<String> = Vec::new();
    match kind {
        OrphanKind::RunAttachment => {
            let mut by_workspace: HashMap<WorkspaceId, Vec<(String, RunId)>> = HashMap::new();
            for key in keys {
                if let Some(parsed) = orphans::parse_run_attachment_key(&key) {
                    by_workspace
                        .entry(parsed.workspace_id)
                        .or_default()
                        .push((key, parsed.run_id));
                }
            }
            for (workspace, items) in by_workspace {
                let runs: Vec<RunId> = items
                    .iter()
                    .map(|(_, run)| *run)
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let keys: Vec<String> = items.iter().map(|(key, _)| key.clone()).collect();
                match stores
                    .storage
                    .referenced_attachment_keys(&scope_of(workspace), &runs, &keys)
                    .await
                {
                    Ok(referenced) => {
                        doomed.extend(keys.into_iter().filter(|key| !referenced.contains(key)));
                    }
                    Err(err) => tracing::warn!(error = %err, "looking up run attachments failed"),
                }
            }
        }
        OrphanKind::Example => {
            let mut by_workspace: HashMap<WorkspaceId, Vec<(String, ExampleId, uuid::Uuid)>> =
                HashMap::new();
            for key in keys {
                if let Some(parsed) = orphans::parse_example_blob_key(&key) {
                    by_workspace.entry(parsed.workspace_id).or_default().push((
                        key,
                        parsed.example_id,
                        parsed.upload,
                    ));
                }
            }
            for (workspace, items) in by_workspace {
                let uploads: Vec<(ExampleId, uuid::Uuid)> = items
                    .iter()
                    .map(|(_, example, upload)| (*example, *upload))
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                match stores
                    .meta
                    .examples()
                    .referenced_uploads(&scope_of(workspace), &uploads)
                    .await
                {
                    Ok(referenced) => doomed.extend(
                        items
                            .into_iter()
                            .filter(|(_, example, upload)| {
                                !referenced.contains(&(*example, *upload))
                            })
                            .map(|(key, _, _)| key),
                    ),
                    Err(err) => tracing::warn!(error = %err, "looking up example blobs failed"),
                }
            }
        }
    }
    let mut deleted = 0;
    for key in doomed {
        match stores.blob.delete_orphan(&key).await {
            Ok(()) => deleted += 1,
            Err(err) => tracing::warn!(error = %err, "deleting an orphaned blob failed"),
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use bytes::Bytes;
    use futures_util::TryStreamExt as _;
    use orrery_core::ids::{EventId, ProjectId, TraceId};
    use orrery_core::job::{JobKind, JobStatus};
    use orrery_core::run::{RunAttachment, RunIdentity};
    use orrery_meta::testing::TestDatabase;
    use orrery_meta::{DatasetWrite, ExampleChange, ExampleValue, NewDataset, NewExample};
    use orrery_queue::{Holder, LeaseRequest, NewJob, QueueConfig};
    use orrery_storage::WriteBatch;
    use orrery_storage::testing::TestClickHouse;

    use super::*;

    fn stores(ch: &TestClickHouse, db: &TestDatabase) -> Stores {
        Stores {
            storage: Arc::new(ch.storage.clone()),
            meta: db.meta.clone(),
            blob: BlobStore::in_memory(),
        }
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn the_reaper_requeues_expired_leases_until_stopped() {
        let db = TestDatabase::create().await;
        let ch = TestClickHouse::create().await;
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
            stores(&ch, &db),
            &LoopConfig {
                reap_interval: Duration::from_millis(50),
                depth_interval: Duration::from_millis(50),
                ..LoopConfig::default()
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
        ch.drop().await;
        db.drop().await;
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn one_process_runs_each_compaction_and_reports_it() {
        let db = TestDatabase::create().await;
        let ch = TestClickHouse::create().await;
        let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
        let tenant = db.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();
        let kind = JobKind::new(JobKind::CREDENTIAL_CHECK).unwrap();
        let finished = |key: &'static str| {
            let queue = queue.clone();
            let kind = kind.clone();
            async move {
                let id = queue
                    .enqueue(&scope, &[NewJob::new(kind, key)])
                    .await
                    .unwrap()
                    .first()
                    .unwrap()
                    .id;
                queue.cancel(&scope, id).await.unwrap();
                id
            }
        };
        let first = finished("compact-first").await;
        let config = LoopConfig {
            compaction_interval: Duration::from_millis(100),
            job_retention: Duration::ZERO,
            job_compaction_enabled: true,
            ..LoopConfig::default()
        };

        // Held: nothing is compacted, and the backlog is still reported.
        let held = LoopConfig {
            job_compaction_enabled: false,
            ..config
        };
        let (mut one, mut other) = (None, None);
        let report = compact(&queue, &db.meta, &held, &mut one).await.unwrap();
        assert_eq!(
            (report.outcome, report.compacted, report.backlog),
            (CompactionOutcome::Held, 0, Some(1))
        );
        assert!(queue.get(&scope, first).await.unwrap().is_some());

        // The process that ran keeps the compactor lock between its runs,
        // so another process starts none in between, and reports a backlog
        // of 0 (other tests of this binary may write the gauge meanwhile,
        // but only the 0 of their empty backlogs).
        metrics().queue_compaction_backlog.set(123_456);
        assert!(
            compact(&queue, &db.meta, &config, &mut other)
                .await
                .is_none()
        );
        assert_eq!(metrics().queue_compaction_backlog.get(), 0);
        assert!(queue.get(&scope, first).await.unwrap().is_some());
        one.take().unwrap().release().await;

        // The loops' first tick compacts at once, a later tick what
        // finished since, and the stop stays prompt.
        let loops = Loops::start(&queue, stores(&ch, &db), &config);
        let deadline = Instant::now() + Duration::from_secs(10);
        while queue.get(&scope, first).await.unwrap().is_some() {
            assert!(Instant::now() < deadline, "the first tick did not compact");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let second = finished("compact-second").await;
        while queue.get(&scope, second).await.unwrap().is_some() {
            assert!(Instant::now() < deadline, "a later tick did not compact");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = Instant::now();
        loops.stop().await;
        assert!(started.elapsed() < Duration::from_secs(2));
        // The stop released the loops' lock.
        let lock = LeaderLock::try_acquire(db.meta.pool(), JOB_COMPACTOR_LOCK)
            .await
            .unwrap();
        assert!(lock.is_some());
        lock.unwrap().release().await;
        let again = queue
            .enqueue(&scope, &[NewJob::new(kind.clone(), "compact-first")])
            .await
            .unwrap();
        assert_eq!(
            again.first().map(|job| (job.id, job.created)),
            Some((first, false))
        );
        ch.drop().await;
        db.drop().await;
    }

    /// The advisory locks held in `db`'s database.
    async fn advisory_locks(db: &TestDatabase) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(db.meta.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn the_compactor_leader_keeps_its_lock_until_it_ends() {
        let db = TestDatabase::create().await;
        let queue = JobQueue::new(db.meta.pool().clone(), QueueConfig::default());
        let held = LoopConfig::default();
        let (mut one, mut other) = (None, None);
        let run = async |leader: &mut Option<LeaderLock>| {
            compact(&queue, &db.meta, &held, leader)
                .await
                .map(|report| report.outcome)
        };

        // The process that ran first runs every run while it lives; the
        // other starts none in between.
        assert_eq!(run(&mut one).await, Some(CompactionOutcome::Held));
        assert_eq!(run(&mut other).await, None);
        assert_eq!(run(&mut one).await, Some(CompactionOutcome::Held));
        assert_eq!(run(&mut other).await, None);

        // A leader whose lock connection ended takes the lock again.
        let ended: Vec<bool> = sqlx::query_scalar(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_all(db.meta.pool())
        .await
        .unwrap();
        assert_eq!(ended, vec![true]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while advisory_locks(&db).await > 0 {
            assert!(Instant::now() < deadline, "the lock outlived its session");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(run(&mut one).await, Some(CompactionOutcome::Held));
        assert_eq!(run(&mut other).await, None);

        // Once it is gone, the other process leads.
        one.take().unwrap().release().await;
        assert_eq!(run(&mut other).await, Some(CompactionOutcome::Held));
        assert_eq!(run(&mut one).await, None);
        other.take().unwrap().release().await;
        assert_eq!(advisory_locks(&db).await, 0);
        db.drop().await;
    }

    async fn upload(writer: orrery_blob::AttachmentWriter) -> orrery_core::run::Attachment {
        let mut writer = writer;
        writer.write(Bytes::from_static(b"hi")).await.unwrap();
        writer.finish("a.txt", "text/plain").await.unwrap()
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn the_sweep_deletes_only_unreferenced_blobs() {
        let db = TestDatabase::create().await;
        let ch = TestClickHouse::create().await;
        let stores = stores(&ch, &db);
        let tenant = db.meta.ensure_local_tenant().await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = tenant.workspace.scope();

        // A run attachment that its run's row points to, and one of the
        // same run that a crashed request left behind.
        let identity = RunIdentity {
            workspace_id: scope.workspace_id(),
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            run_id: RunId::new_v7(),
            start_time: Timestamp::now(),
        };
        let blob = &stores.blob;
        let pointed = upload(
            blob.run_attachment_writer(&identity, EventId::new_v7(), 0, 64)
                .unwrap(),
        )
        .await;
        let orphan = upload(
            blob.run_attachment_writer(&identity, EventId::new_v7(), 0, 64)
                .unwrap(),
        )
        .await;
        let mut batch = WriteBatch::new(scope);
        batch.attachments = vec![RunAttachment {
            identity,
            attachment: pointed.clone(),
            seq: 1,
            received_at: Timestamp::now(),
        }];
        stores.storage.write(batch).await.unwrap();

        // An example blob a revision points to, and one of a write that
        // never committed.
        let dataset = db
            .meta
            .datasets()
            .create(
                &scope,
                NewDataset {
                    name: "sweep".to_owned(),
                    ..NewDataset::default()
                },
            )
            .await
            .unwrap()
            .id;
        let example = ExampleId::new_v7();
        let kept = upload(
            blob.example_attachment_writer(&scope, dataset, example, uuid::Uuid::now_v7(), 0, 64)
                .unwrap(),
        )
        .await;
        let abandoned = upload(
            blob.example_attachment_writer(&scope, dataset, example, uuid::Uuid::now_v7(), 0, 64)
                .unwrap(),
        )
        .await;
        let change = ExampleChange::Create(NewExample {
            id: example,
            created_at: None,
            inputs: ExampleValue::Inline("{}".to_owned()),
            outputs: None,
            metadata: serde_json::Map::new(),
            splits: vec!["base".to_owned()],
            source_run_id: None,
            attachments: BTreeMap::from([("a".to_owned(), kept.clone())]),
        });
        db.meta
            .examples()
            .write(
                &scope,
                vec![DatasetWrite {
                    dataset_id: dataset,
                    changes: vec![change],
                }],
            )
            .await
            .unwrap();

        // Within the grace period nothing is deleted.
        let past = Timestamp::now().saturating_add_micros(-60_000_000);
        assert_eq!(sweep(&stores, past).await, 0);
        let future = Timestamp::now().saturating_add_micros(60_000_000);
        assert_eq!(sweep(&stores, future).await, 2);
        let mut left: Vec<String> = Vec::new();
        for kind in OrphanKind::ALL {
            let keys: Vec<String> = blob.stale_blobs(kind, future).try_collect().await.unwrap();
            left.extend(keys);
        }
        left.sort();
        let mut expected = vec![pointed.blob_key, kept.blob_key];
        expected.sort();
        assert_eq!(left, expected);
        assert!(!left.contains(&orphan.blob_key) && !left.contains(&abandoned.blob_key));
        // A second sweep finds nothing more.
        assert_eq!(sweep(&stores, future).await, 0);
        ch.drop().await;
        db.drop().await;
    }
}

#[cfg(test)]
mod security_limits {
    use super::{LoopConfig, every};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio::sync::watch;

    #[tokio::test(start_paused = true)]
    async fn lim041_050_periodic_defaults_and_lowered_clock_boundaries() {
        let config = LoopConfig::default();
        assert_eq!(config.reap_interval, Duration::from_secs(5));
        assert_eq!(config.depth_interval, Duration::from_secs(15));
        assert_eq!(config.sweep_interval, Duration::from_secs(3600));
        assert_eq!(config.orphan_grace, Duration::from_secs(86400));
        assert_eq!(config.compaction_interval, Duration::from_secs(3600));
        for interval in [
            config.reap_interval,
            config.depth_interval,
            config.sweep_interval,
            Duration::from_millis(50),
        ] {
            let (stop, stopped) = watch::channel(false);
            let count = Arc::new(AtomicUsize::new(0));
            let ticks = Arc::clone(&count);
            let task = tokio::spawn(every(interval, stopped, move || {
                ticks.fetch_add(1, Ordering::SeqCst);
                async {}
            }));
            tokio::task::yield_now().await;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            tokio::time::advance(
                interval
                    .checked_sub(Duration::from_millis(1))
                    .expect("positive interval"),
            )
            .await;
            tokio::task::yield_now().await;
            assert_eq!(count.load(Ordering::SeqCst), 1);
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            assert_eq!(count.load(Ordering::SeqCst), 2);
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            assert_eq!(count.load(Ordering::SeqCst), 2);
            stop.send(true).expect("timer task is alive");
            task.await.expect("timer stops cleanly");
            tokio::time::advance(interval).await;
            assert_eq!(count.load(Ordering::SeqCst), 2);
        }
    }
}
