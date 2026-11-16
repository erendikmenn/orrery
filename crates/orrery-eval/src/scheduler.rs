//! The rule scheduler (`docs/architecture.md` section 5.4,
//! `docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! Each tick walks the enabled rules, least recently scanned first,
//! within a time budget. For each rule it reads the runs received since
//! each cursor (fresh: up to `now - grace`; settle: up to
//! `now - max(grace, settle horizon)`) through the trace store's
//! changed-runs read, a page at a time, samples them, and enqueues one
//! `evaluate_run` job per sampled run in the transaction that moves the
//! cursor past the page, only if the cursor is still where the page was
//! read from: a restart resumes after the last page, and a concurrent
//! scheduler's page is enqueued once. Then it adds a page or two of the
//! rule's backfill while the rule's queued backfill jobs are few.
//!
//! [`Scheduler::run`] ticks only while this process holds the scheduler
//! lock ([`orrery_meta::LeaderLock`]), so one process scans at a time;
//! the others retry the lock every few seconds.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceScope};
use orrery_core::job::Priority;
use orrery_core::metrics::{OutcomeLabels, PassLabels, metrics};
use orrery_core::query::{
    ChangedRunsCursor, ChangedRunsQuery, RunQuery, RunSort, SortDirection, SortField, TimeRange,
};
use orrery_core::rule::{
    MAX_DATASET_EXPERIMENTS, RuleCursor, RuleTarget, idempotency_key, sampled, scan_filter,
};
use orrery_core::run::RunSummary;
use orrery_core::time::Timestamp;
use orrery_meta::{
    BackfillStatus, EvaluatorRules, LeaderLock, MetaStore, RULE_SCHEDULER_LOCK, Rule, ScanPass,
};
use orrery_queue::{JobQueue, MAX_ENQUEUE, NewJob, enqueue_with};
use orrery_storage::{SettledOrphan, Storage};
use tokio::sync::watch;

use crate::error::EvalError;
use crate::jobs::{EvaluatorSpec, JobOrigin, TargetRun, evaluate_run};

/// The earlier completed prefix of two scan streams. At the same receive
/// time, `at(time)` follows every concrete last-run position.
fn earlier_cursor(left: RuleCursor, right: RuleCursor) -> RuleCursor {
    match left.received_at.cmp(&right.received_at) {
        std::cmp::Ordering::Less => left,
        std::cmp::Ordering::Greater => right,
        std::cmp::Ordering::Equal => match (left.last, right.last) {
            (None, _) => right,
            (_, None) => left,
            (Some(a), Some(b)) => {
                if a <= b {
                    left
                } else {
                    right
                }
            }
        },
    }
}

fn orphan_cursor(position: ChangedRunsCursor) -> RuleCursor {
    RuleCursor {
        received_at: position.last_received_at,
        last: Some((position.start_time, position.run_id)),
    }
}

/// Only the prefix observed in both bounded streams may move the shared
/// cursor. A fetched row beyond that prefix is read again on the next page.
struct ScanPage {
    runs: Vec<RunSummary>,
    next: RuleCursor,
}

impl ScanPage {
    fn from_streams(
        roots: Vec<RunSummary>,
        orphans: Vec<SettledOrphan>,
        limit: u32,
        until: Timestamp,
    ) -> Result<Self, EvalError> {
        let root_end = if u32::try_from(roots.len()).unwrap_or(u32::MAX) >= limit {
            roots
                .last()
                .and_then(RuleCursor::after_run)
                .ok_or(EvalError::Invalid("a root page without a receive position"))?
        } else {
            RuleCursor::at(until)
        };
        let orphan_end = if u32::try_from(orphans.len()).unwrap_or(u32::MAX) >= limit {
            orphans
                .last()
                .map(|run| orphan_cursor(run.position))
                .ok_or(EvalError::Invalid(
                    "an orphan page without a receive position",
                ))?
        } else {
            RuleCursor::at(until)
        };
        let mut next = earlier_cursor(root_end, orphan_end);
        let mut runs = Vec::with_capacity(roots.len() + orphans.len());
        for run in roots {
            let position = RuleCursor::after_run(&run)
                .ok_or(EvalError::Invalid("a run without a receive time"))?;
            if earlier_cursor(position, next) == position {
                runs.push((position, run));
            }
        }
        for orphan in orphans {
            let position = orphan_cursor(orphan.position);
            if earlier_cursor(position, next) == position {
                runs.push((position, orphan.run));
            }
        }
        if runs.len() > MAX_ENQUEUE {
            // Both reads may contribute to one transaction. Keep a complete
            // bounded prefix so the queue limit cannot strand either tail.
            runs.sort_by_key(|(position, _)| (position.received_at, position.last));
            runs.truncate(MAX_ENQUEUE);
            next = runs
                .last()
                .map(|(position, _)| *position)
                .ok_or(EvalError::Invalid(
                    "an enqueue page without a receive position",
                ))?;
        }
        Ok(Self {
            runs: runs.into_iter().map(|(_, run)| run).collect(),
            next,
        })
    }
}

/// Independent clock domains used by scheduler eligibility and work budgets.
/// This Rust boundary is injectable; it never changes Postgres lease time.
pub trait SchedulerClock: std::fmt::Debug + Send + Sync {
    /// Server wall time for eligibility and lag reporting.
    fn wall(&self) -> Timestamp;
    /// Monotonic elapsed duration from an arbitrary fixed origin.
    fn monotonic(&self) -> Duration;
}

#[derive(Debug)]
struct SystemSchedulerClock {
    origin: Instant,
}

impl SchedulerClock for SystemSchedulerClock {
    fn wall(&self) -> Timestamp {
        Timestamp::now()
    }

    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Tuning of the scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerConfig {
    /// Between ticks.
    pub tick_interval: Duration,
    /// Between attempts to take the scheduler lock.
    pub leader_retry: Duration,
    /// Runs one changed-runs read returns at most.
    pub page_size: u32,
    /// Pages one pass of one rule reads in a tick at most.
    pub max_pages: u32,
    /// Rules one tick looks at at most.
    pub max_rules: u32,
    /// How long one tick may run; the rules it does not reach come first
    /// in the next.
    pub tick_budget: Duration,
    /// Rules one tick scans at once. Scans of different rules are
    /// independent (each page's jobs and cursor move in one transaction on
    /// its own rule row), so a slow rule, a backfill page or a slow store no
    /// longer holds every other rule's tick behind it.
    pub scan_concurrency: usize,
    /// How far behind the present the settle cursor stays.
    pub settle_horizon: Duration,
    /// Runs one backfill page reads.
    pub backfill_page: u32,
    /// Backfill pages of one rule in a tick at most.
    pub backfill_pages: u32,
    /// A backfill adds a page only while its rule has fewer queued
    /// backfill jobs than this.
    pub backfill_queue_limit: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            tick_interval: Duration::from_secs(2),
            leader_retry: Duration::from_secs(5),
            page_size: 500,
            max_pages: 4,
            max_rules: 1_000,
            tick_budget: Duration::from_secs(10),
            scan_concurrency: 8,
            settle_horizon: orrery_core::rule::SETTLE_HORIZON,
            backfill_page: 200,
            backfill_pages: 2,
            backfill_queue_limit: 2_000,
        }
    }
}

/// What one tick did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Rules scanned.
    pub rules: usize,
    /// Rules whose scan failed.
    pub failed: usize,
    /// Runs read by the online scans.
    pub runs_scanned: u64,
    /// Jobs the online scans enqueued.
    pub jobs_enqueued: u64,
    /// Runs read by backfills.
    pub backfill_runs: u64,
    /// Jobs backfills enqueued.
    pub backfill_jobs: u64,
}

/// What one rule's scan did.
#[derive(Clone, Copy, Debug, Default)]
struct RuleReport {
    scanned: u64,
    enqueued: u64,
    backfill_scanned: u64,
    backfill_enqueued: u64,
}

/// The rule scheduler.
#[derive(Clone, Debug)]
pub struct Scheduler {
    meta: MetaStore,
    queue: JobQueue,
    storage: Arc<dyn Storage>,
    config: SchedulerConfig,
    clock: Arc<dyn SchedulerClock>,
}

/// What a rule's scans need besides the rule.
struct Context {
    spec: EvaluatorSpec,
    projects: Vec<ProjectId>,
    datasets: HashMap<ProjectId, (DatasetId, Option<i64>)>,
    filter: RunFilter,
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

impl Scheduler {
    /// A scheduler over the stores.
    pub fn new(
        meta: MetaStore,
        queue: JobQueue,
        storage: Arc<dyn Storage>,
        config: SchedulerConfig,
    ) -> Self {
        Self {
            meta,
            queue,
            storage,
            config,
            clock: Arc::new(SystemSchedulerClock {
                origin: Instant::now(),
            }),
        }
    }

    /// Replaces only scheduler wall/elapsed clocks, for deterministic tests or
    /// embedded orchestration. Database fencing and run-loop sleeps stay real.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn SchedulerClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Ticks every [`SchedulerConfig::tick_interval`] while this process
    /// holds the scheduler lock, until `stop` is set; releases the lock
    /// then.
    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        let gauge = &metrics().rule_scheduler_leader;
        let mut lock: Option<LeaderLock> = None;
        loop {
            if *stop.borrow() {
                break;
            }
            let holds = match &mut lock {
                Some(held) => held.check().await,
                None => false,
            };
            if !holds {
                if lock.take().is_some() {
                    tracing::warn!(
                        "the rule scheduler lost its lock; another process may lead now"
                    );
                }
                gauge.set(0);
                match LeaderLock::try_acquire(self.meta.pool(), RULE_SCHEDULER_LOCK).await {
                    Ok(Some(held)) => {
                        tracing::info!("this process leads the rule scheduler");
                        lock = Some(held);
                        gauge.set(1);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "taking the rule scheduler lock failed");
                    }
                }
            }
            let wait = if lock.is_some() {
                let tick = tokio::select! {
                    _ = stop.wait_for(|stop| *stop) => None,
                    report = self.tick() => Some(report),
                };
                match tick {
                    None => break,
                    Some(Ok(report)) => {
                        if report.jobs_enqueued + report.backfill_jobs > 0 || report.failed > 0 {
                            tracing::info!(
                                rules = report.rules,
                                failed = report.failed,
                                runs = report.runs_scanned,
                                jobs = report.jobs_enqueued,
                                backfill_runs = report.backfill_runs,
                                backfill_jobs = report.backfill_jobs,
                                "rule scheduler tick"
                            );
                        }
                    }
                    Some(Err(err)) => tracing::warn!(error = %err, "a rule scheduler tick failed"),
                }
                self.config.tick_interval
            } else {
                self.config.leader_retry
            };
            tokio::select! {
                _ = stop.wait_for(|stop| *stop) => break,
                () = tokio::time::sleep(wait) => {}
            }
        }
        gauge.set(0);
        if let Some(lock) = lock {
            lock.release().await;
        }
    }

    /// One tick over the enabled rules, least recently scanned first,
    /// within the tick budget.
    pub async fn tick(&self) -> Result<TickReport, EvalError> {
        let started = self.clock.monotonic();
        let result = self.tick_rules(started).await;
        metrics()
            .rule_tick_duration
            .observe(self.clock.monotonic().saturating_sub(started).as_secs_f64());
        metrics()
            .rule_ticks
            .get_or_create(&OutcomeLabels {
                outcome: if result.is_ok() { "ok" } else { "error" },
            })
            .inc();
        result
    }

    async fn tick_rules(&self, started: Duration) -> Result<TickReport, EvalError> {
        let rules = self
            .meta
            .evaluator_rules()
            .due(self.config.max_rules)
            .await?;
        let now = self.clock.wall();
        // The rules come least recently scanned first: up to
        // `scan_concurrency` are scanned at once, each started only while
        // the tick's budget lasts, so the rules it does not reach still come
        // first in the next tick.
        let scans = futures_util::stream::iter(rules)
            .map(|rule| async move {
                if self.clock.monotonic().saturating_sub(started) >= self.config.tick_budget {
                    return None;
                }
                let outcome = self.scan_rule(&rule, now).await;
                let error = match &outcome {
                    Ok(_) => None,
                    Err(err) => {
                        tracing::warn!(rule = %rule.id, error = %err, "scanning a rule failed");
                        Some(err.rule_message())
                    }
                };
                if let Err(err) = self
                    .meta
                    .evaluator_rules()
                    .record_tick(rule.id, error.as_deref())
                    .await
                {
                    tracing::warn!(rule = %rule.id, error = %err, "recording a rule's scan failed");
                }
                Some((outcome, now.micros_since(rule.fresh.received_at)))
            })
            .buffered(self.config.scan_concurrency.max(1))
            .collect::<Vec<_>>()
            .await;
        let mut report = TickReport::default();
        let mut lag = 0_i64;
        for (outcome, rule_lag) in scans.into_iter().flatten() {
            report.rules += 1;
            match outcome {
                Ok(rule_report) => {
                    report.runs_scanned += rule_report.scanned;
                    report.jobs_enqueued += rule_report.enqueued;
                    report.backfill_runs += rule_report.backfill_scanned;
                    report.backfill_jobs += rule_report.backfill_enqueued;
                }
                Err(_) => report.failed += 1,
            }
            lag = lag.max(rule_lag);
        }
        metrics().rule_watermark_lag.set(lag / 1_000_000);
        Ok(report)
    }

    /// The evaluator, projects and datasets of `rule`'s scans.
    async fn context(&self, rule: &Rule) -> Result<Context, EvalError> {
        let scope = rule.scope();
        let evaluator = self
            .meta
            .evaluators()
            .get(&scope, rule.evaluator_id)
            .await?
            .ok_or(EvalError::MissingEvaluator)?;
        let revision = self
            .meta
            .evaluators()
            .revision(&scope, evaluator.id, evaluator.revision, false)
            .await?
            .ok_or(EvalError::MissingEvaluator)?;
        let credential = match revision.provider_credential_id {
            Some(id) => Some(
                self.meta
                    .provider_credentials()
                    .get(&scope, id)
                    .await?
                    .ok_or(EvalError::MissingCredential)?,
            ),
            None => None,
        };
        let spec = EvaluatorSpec::of_revision(&revision, credential);
        let projects = match rule.target {
            RuleTarget::Project(project) | RuleTarget::Experiment(project) => vec![project],
            RuleTarget::Dataset(dataset) => {
                self.meta
                    .projects()
                    .experiments_of(&scope, dataset, MAX_DATASET_EXPERIMENTS)
                    .await?
            }
        };
        let datasets = self
            .meta
            .projects()
            .experiment_datasets(&scope, &projects)
            .await?;
        Ok(Context {
            spec,
            projects,
            datasets,
            filter: scan_filter(rule.filter.as_ref()),
        })
    }

    async fn scan_rule(&self, rule: &Rule, now: Timestamp) -> Result<RuleReport, EvalError> {
        let context = self.context(rule).await?;
        let mut report = RuleReport::default();
        let grace = Duration::from_secs(u64::from(rule.grace_seconds));
        let fresh_until = now.saturating_add_micros(-micros(grace));
        // The pass that stays the settle horizon behind also reaches the
        // runs of settled rootless traces whose parent never arrived, for a
        // rule with the default filter (ADR 0041).
        let settled = grace >= self.config.settle_horizon;
        let (scanned, enqueued) = self
            .scan(
                rule,
                &context,
                ScanPass::Fresh,
                rule.fresh,
                fresh_until,
                settled,
            )
            .await?;
        report.scanned += scanned;
        report.enqueued += enqueued;
        if !settled {
            let settle_until = now.saturating_add_micros(-micros(self.config.settle_horizon));
            let (scanned, enqueued) = self
                .scan(
                    rule,
                    &context,
                    ScanPass::Settle,
                    rule.settle,
                    settle_until,
                    true,
                )
                .await?;
            report.scanned += scanned;
            report.enqueued += enqueued;
        }
        if rule
            .backfill
            .as_ref()
            .is_some_and(|b| b.status == BackfillStatus::Running)
        {
            let (scanned, enqueued) = self.backfill(rule, &context).await?;
            report.backfill_scanned = scanned;
            report.backfill_enqueued = enqueued;
        }
        Ok(report)
    }

    /// The job of `rule` for `run`, when the rule samples it.
    fn job_for(
        rule: &Rule,
        context: &Context,
        run: &RunSummary,
        dataset: Option<(DatasetId, Option<i64>)>,
        priority: Priority,
    ) -> Result<Option<NewJob>, EvalError> {
        if !sampled(rule.id, run.id, rule.sampling_rate) {
            return Ok(None);
        }
        let target = TargetRun::of(run, dataset);
        let origin = JobOrigin {
            rule_id: Some(rule.id),
            experiment_id: dataset.map(|_| run.project_id),
            priority,
            dry_run: false,
        };
        let key = idempotency_key(rule.id, run.id, context.spec.key_id());
        evaluate_run(key, &context.spec, &target, &origin).map(Some)
    }

    /// The priority of `rule`'s online jobs: experiments' runs at
    /// experiment priority, the others interactive.
    fn online_priority(rule: &Rule) -> Priority {
        match rule.target {
            RuleTarget::Project(_) => Priority::Interactive,
            RuleTarget::Dataset(_) | RuleTarget::Experiment(_) => Priority::Experiment,
        }
    }

    /// Enqueues `jobs` and moves `rule`'s `pass` cursor from `from` to
    /// `to` in one transaction; whether the cursor moved (else another
    /// scheduler moved it first, and nothing was enqueued) and the jobs
    /// created.
    async fn commit_page(
        &self,
        rule: &Rule,
        pass: ScanPass,
        from: RuleCursor,
        to: RuleCursor,
        scanned: u64,
        jobs: &[NewJob],
    ) -> Result<Option<u64>, EvalError> {
        let scope: WorkspaceScope = rule.scope();
        let mut tx = self
            .meta
            .pool()
            .begin()
            .await
            .map_err(orrery_meta::MetaError::from)?;
        let enqueued = enqueue_with(&mut tx, &scope, jobs).await?;
        let created = u64::try_from(enqueued.iter().filter(|e| e.created).count()).unwrap_or(0);
        let moved =
            EvaluatorRules::advance_with(&mut tx, rule.id, pass, from, to, scanned, created)
                .await?;
        if !moved {
            tx.rollback().await.map_err(orrery_meta::MetaError::from)?;
            return Ok(None);
        }
        tx.commit().await.map_err(orrery_meta::MetaError::from)?;
        Ok(Some(created))
    }

    /// One bounded page from each enabled stream, using the same seek and
    /// upper bound. SQL eligibility precedes the orphan limit; its scan
    /// position is the trace's latest receive time, not the run's own time.
    async fn read_scan_page(
        &self,
        rule: &Rule,
        context: &Context,
        cursor: RuleCursor,
        until: Timestamp,
        settled: bool,
    ) -> Result<ScanPage, EvalError> {
        if context.projects.is_empty() {
            return Ok(ScanPage {
                runs: Vec::new(),
                next: RuleCursor::at(until),
            });
        }
        let mut query = ChangedRunsQuery {
            project_ids: context.projects.clone(),
            since: cursor.since(),
            until: Some(until),
            filter: Some(context.filter.clone()),
            after: cursor.after(),
            limit: self.config.page_size,
        };
        let scope = rule.scope();
        let roots = self.storage.changed_runs(&scope, &query).await?;
        let orphans = if settled && rule.filter.is_none() {
            let parented = RunFilter::Compare {
                op: CompareOp::Eq,
                field: RunField::IsRoot,
                value: FilterValue::Bool(false),
            };
            query.filter = Some(scan_filter(Some(&parented)));
            self.storage.settled_orphans(&scope, &query).await?
        } else {
            Vec::new()
        };
        if !roots.is_empty() || !orphans.is_empty() {
            orrery_core::failpoint::crash(
                orrery_core::failpoint::SCHEDULER_PAGE_READ_BEFORE_ENQUEUE,
            );
        }
        ScanPage::from_streams(roots, orphans, self.config.page_size, until)
    }

    /// One pass over the shared root/orphan scan order, at most
    /// `max_pages` paired pages. Only their common frontier is committed.
    async fn scan(
        &self,
        rule: &Rule,
        context: &Context,
        pass: ScanPass,
        mut cursor: RuleCursor,
        until: Timestamp,
        settled: bool,
    ) -> Result<(u64, u64), EvalError> {
        let mut totals = (0_u64, 0_u64);
        let labels = PassLabels {
            pass: pass.as_str(),
        };
        for _ in 0..self.config.max_pages {
            if until < cursor.received_at || (until == cursor.received_at && cursor.last.is_none())
            {
                break;
            }
            let ScanPage { runs, next } = self
                .read_scan_page(rule, context, cursor, until, settled)
                .await?;
            let mut jobs = Vec::new();
            for run in &runs {
                if let Some(job) = Self::job_for(
                    rule,
                    context,
                    run,
                    context.datasets.get(&run.project_id).copied(),
                    Self::online_priority(rule),
                )? {
                    jobs.push(job);
                }
            }
            let scanned = u64::try_from(runs.len()).unwrap_or(0);
            let Some(created) = self
                .commit_page(rule, pass, cursor, next, scanned, &jobs)
                .await?
            else {
                break;
            };
            metrics()
                .rule_runs_scanned
                .get_or_create(&labels)
                .inc_by(scanned);
            metrics()
                .rule_jobs_enqueued
                .get_or_create(&labels)
                .inc_by(created);
            totals.0 += scanned;
            totals.1 += created;
            cursor = next;
            if next.last.is_none() {
                break;
            }
        }
        Ok(totals)
    }

    /// The project after `current` (in id order) of `rule`'s backfill.
    async fn next_backfill_project(
        &self,
        rule: &Rule,
        current: Option<ProjectId>,
    ) -> Result<Option<ProjectId>, EvalError> {
        match rule.target {
            RuleTarget::Project(project) | RuleTarget::Experiment(project) => {
                Ok(current.is_none().then_some(project))
            }
            RuleTarget::Dataset(dataset) => Ok(self
                .meta
                .projects()
                .next_experiment(&rule.scope(), dataset, current)
                .await?),
        }
    }

    async fn backfill_jobs(
        &self,
        rule: &Rule,
        context: &Context,
        project: Option<ProjectId>,
        runs: &[RunSummary],
    ) -> Result<Vec<NewJob>, EvalError> {
        let scope = rule.scope();
        // Backfills visit every experiment, including those outside
        // the bounded online scan. Resolve this page independently.
        let projects: Vec<_> = project.into_iter().collect();
        let datasets = self
            .meta
            .projects()
            .experiment_datasets(&scope, &projects)
            .await?;
        let mut jobs = Vec::new();
        for run in runs {
            if let Some(job) = Self::job_for(
                rule,
                context,
                run,
                datasets.get(&run.project_id).copied(),
                Priority::Backfill,
            )? {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }

    /// A page or two of `rule`'s running backfill, while its queued
    /// backfill jobs are few.
    async fn backfill(&self, rule: &Rule, context: &Context) -> Result<(u64, u64), EvalError> {
        let Some(backfill) = &rule.backfill else {
            return Ok((0, 0));
        };
        let scope = rule.scope();
        let labels = PassLabels { pass: "backfill" };
        let mut position = (backfill.project_id, backfill.cursor.clone());
        let mut totals = (0_u64, 0_u64);
        for _ in 0..self.config.backfill_pages {
            let queued = self
                .queue
                .queued_rule_jobs(&scope, rule.id, Priority::Backfill)
                .await?;
            if queued >= self.config.backfill_queue_limit {
                break;
            }
            // A project deleted since the backfill reached it has no scan
            // left: step past it. Its jobs would fail admission on every
            // tick. Filtering `experiment_datasets` instead would not do:
            // a run without a dataset gets no `experiment_id` and no
            // example, so it would pass admission as a reference-less job.
            let (project, cursor) = match position.0 {
                Some(project) if self.meta.projects().get(&scope, project).await?.is_some() => {
                    (Some(project), position.1.clone())
                }
                Some(gone) => (self.next_backfill_project(rule, Some(gone)).await?, None),
                None => (self.next_backfill_project(rule, None).await?, None),
            };
            let (runs, next, done) = match project {
                None => (Vec::new(), (None, None), true),
                Some(project) => {
                    let mut query = RunQuery::new(
                        vec![project],
                        TimeRange {
                            from: backfill.from,
                            to: backfill.to,
                        },
                    );
                    query.filter = Some(context.filter.clone());
                    query.sort = RunSort {
                        field: SortField::StartTime,
                        direction: SortDirection::Asc,
                    };
                    query.include_feedback_stats = false;
                    query.cursor = cursor;
                    query.limit = self.config.backfill_page;
                    let page = self.storage.query_runs(&scope, &query).await?;
                    match page.next_cursor {
                        Some(cursor) => (page.items, (Some(project), Some(cursor)), false),
                        None => match self.next_backfill_project(rule, Some(project)).await? {
                            Some(next) => (page.items, (Some(next), None), false),
                            None => (page.items, (Some(project), None), true),
                        },
                    }
                }
            };
            let jobs = self.backfill_jobs(rule, context, project, &runs).await?;
            let scanned = u64::try_from(runs.len()).unwrap_or(0);
            let mut tx = self
                .meta
                .pool()
                .begin()
                .await
                .map_err(orrery_meta::MetaError::from)?;
            let enqueued = enqueue_with(&mut tx, &scope, &jobs).await?;
            let created = u64::try_from(enqueued.iter().filter(|e| e.created).count()).unwrap_or(0);
            let moved = EvaluatorRules::advance_backfill_with(
                &mut tx,
                rule.id,
                backfill.started_at,
                (position.0, position.1.as_deref()),
                (next.0, next.1.as_deref()),
                done,
                scanned,
                created,
            )
            .await?;
            if !moved {
                tx.rollback().await.map_err(orrery_meta::MetaError::from)?;
                break;
            }
            tx.commit().await.map_err(orrery_meta::MetaError::from)?;
            metrics()
                .rule_runs_scanned
                .get_or_create(&labels)
                .inc_by(scanned);
            metrics()
                .rule_jobs_enqueued
                .get_or_create(&labels)
                .inc_by(created);
            totals.0 += scanned;
            totals.1 += created;
            if done {
                tracing::info!(rule = %rule.id, "a rule's backfill finished");
                break;
            }
            position = next;
        }
        Ok(totals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_clock_measures_time_from_its_origin() {
        let clock = SystemSchedulerClock {
            origin: Instant::now(),
        };
        let before = clock.monotonic();
        std::thread::sleep(Duration::from_millis(20));
        assert!(clock.monotonic().saturating_sub(before) >= Duration::from_millis(20));
    }
}
