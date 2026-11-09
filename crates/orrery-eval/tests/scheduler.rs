//! The rule scheduler against real ClickHouse and Postgres
//! (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`):
//! no missed and no duplicate jobs across restarts, concurrent schedulers,
//! late updates within the grace period and rows that become visible
//! late; deterministic sampling; dataset rules; resumable backfills held
//! back by the queue's depth.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenarios read best as one block each.
#![allow(clippy::too_many_lines)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orrery_core::dataset::DataType;
use orrery_core::evaluator::EvaluatorConfig;
use orrery_core::ids::{
    EventId, ExampleId, ProjectId, RequestId, RuleId, RunId, TraceId, WorkspaceScope,
};
use orrery_core::job::{JobKind, Priority};
use orrery_core::metrics::metrics;
use orrery_core::rule::{RuleCursor, RuleTarget, sampled};
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity, event_time};
use orrery_core::time::Timestamp;
use orrery_eval::{Scheduler, SchedulerClock, SchedulerConfig, TickReport};
use orrery_meta::testing::TestDatabase;
use orrery_meta::{
    BackfillStatus, EvaluatorWrite, ExperimentDataset, MetaStore, NewDataset, NewProject, RuleWrite,
};
use orrery_queue::{Job, JobFilter, JobQueue, QueueConfig};
use orrery_storage::testing::TestClickHouse;
use orrery_storage::{Storage, WriteBatch};
use serde_json::json;

struct Fixture {
    ch: TestClickHouse,
    pg: TestDatabase,
    queue: JobQueue,
    scope: WorkspaceScope,
    project: ProjectId,
}

impl Fixture {
    async fn new() -> Self {
        let ch = TestClickHouse::create().await;
        let pg = TestDatabase::create().await;
        let name = format!("ws-{}", uuid::Uuid::now_v7().simple());
        let org = pg.meta.organizations().create(&name).await.unwrap();
        let workspace = pg.meta.workspaces().create(org.id, &name).await.unwrap();
        #[allow(clippy::disallowed_methods)]
        let scope = workspace.scope();
        let project = pg
            .meta
            .projects()
            .create(&scope, NewProject::named("p"))
            .await
            .unwrap()
            .id;
        let queue = JobQueue::new(pg.meta.pool().clone(), QueueConfig::default());
        Self {
            ch,
            pg,
            queue,
            scope,
            project,
        }
    }

    fn meta(&self) -> &MetaStore {
        &self.pg.meta
    }

    fn scheduler(&self, config: SchedulerConfig) -> Scheduler {
        Scheduler::new(
            self.pg.meta.clone(),
            self.queue.clone(),
            Arc::new(self.ch.storage.clone()) as Arc<dyn Storage>,
            config,
        )
    }

    async fn evaluator(&self) -> orrery_core::ids::EvaluatorId {
        let config: EvaluatorConfig = serde_json::from_value(json!({"kind": "code", "config": {
            "source": "def evaluate(run, example):\n    return {'score': 1}\n"}}))
        .unwrap();
        self.meta()
            .evaluators()
            .create(
                &self.scope,
                &EvaluatorWrite {
                    name: format!("e-{}", uuid::Uuid::now_v7().simple()),
                    description: None,
                    config,
                    provider_credential_id: None,
                    feedback_keys: vec!["k".to_owned()],
                },
            )
            .await
            .unwrap()
            .id
    }

    async fn rule(&self, target: RuleTarget, grace: u32, rate: f64) -> RuleId {
        let evaluator = self.evaluator().await;
        self.meta()
            .evaluator_rules()
            .create(
                &self.scope,
                &RuleWrite {
                    name: "r".to_owned(),
                    evaluator_id: evaluator,
                    enabled: true,
                    target,
                    filter: None,
                    sampling_rate: rate,
                    grace_seconds: grace,
                },
            )
            .await
            .unwrap()
            .id
    }

    async fn write(&self, events: Vec<RunEvent>) {
        self.ch
            .storage
            .write(WriteBatch::of_events(self.scope, events))
            .await
            .unwrap();
    }

    /// The stored state of `rule`.
    async fn stored(&self, rule: RuleId) -> orrery_meta::Rule {
        self.meta()
            .evaluator_rules()
            .get(&self.scope, rule)
            .await
            .unwrap()
            .unwrap()
    }

    /// Every job of `rule`.
    async fn jobs(&self, rule: RuleId) -> Vec<Job> {
        let filter = JobFilter {
            rule_id: Some(rule),
            ..JobFilter::default()
        };
        let mut jobs = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .queue
                .list(&self.scope, &filter, 200, cursor.as_deref())
                .await
                .unwrap();
            jobs.extend(page.items);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return jobs,
            }
        }
    }

    /// The runs `rule`'s jobs evaluate, checking that none is evaluated
    /// twice.
    async fn evaluated(&self, rule: RuleId) -> HashSet<RunId> {
        let jobs = self.jobs(rule).await;
        let runs: Vec<RunId> = jobs
            .iter()
            .map(|job| job.payload["run"]["id"].as_str().unwrap().parse().unwrap())
            .collect();
        let unique: HashSet<RunId> = runs.iter().copied().collect();
        assert_eq!(unique.len(), runs.len(), "a run was evaluated twice");
        for job in &jobs {
            assert_eq!(job.kind.as_str(), JobKind::EVALUATE_RUN);
        }
        unique
    }

    async fn drop(self) {
        self.ch.drop().await;
        self.pg.drop().await;
    }
}

/// An event of run `run` of `project` received at `received`.
fn event(
    scope: WorkspaceScope,
    project: ProjectId,
    run: RunId,
    start: Timestamp,
    kind: EventKind,
    received: Timestamp,
    fields: RunFields,
) -> RunEvent {
    let request_id = RequestId::new_v7();
    let identity = RunIdentity {
        workspace_id: scope.workspace_id(),
        project_id: project,
        trace_id: TraceId::from_uuid(run.as_uuid()),
        run_id: run,
        start_time: start,
    };
    RunEvent {
        event_time: event_time(kind, start, fields.end_time, None, received),
        identity,
        event_id: EventId::derive(request_id, 0),
        seq: u64::try_from(received.as_micros()).unwrap(),
        kind,
        received_at: received,
        source: EventSource::Langsmith,
        request_id,
        fields,
    }
}

/// A root run that started and ended, received at `received`.
fn ended(scope: WorkspaceScope, project: ProjectId, received: Timestamp) -> (RunId, RunEvent) {
    let run = RunId::new_v7();
    let start = received.saturating_add_micros(-1_000_000);
    let fields = RunFields {
        name: Some("root".to_owned()),
        end_time: Some(received),
        ..RunFields::default()
    };
    (
        run,
        event(
            scope,
            project,
            run,
            start,
            EventKind::Start,
            received,
            fields,
        ),
    )
}

fn quick() -> SchedulerConfig {
    SchedulerConfig {
        page_size: 2,
        max_pages: 50,
        settle_horizon: Duration::from_secs(3),
        ..SchedulerConfig::default()
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn each_run_is_enqueued_once_across_restarts_and_concurrent_schedulers() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 1, 1.0).await;
    let now = Timestamp::now();
    let mut expected = HashSet::new();
    let mut events = Vec::new();
    for _ in 0..5 {
        let (run, event) = ended(f.scope, f.project, now);
        expected.insert(run);
        events.push(event);
    }
    // Not evaluated: an open run, a child run, a run a job wrote.
    let open = RunId::new_v7();
    events.push(event(
        f.scope,
        f.project,
        open,
        now,
        EventKind::Start,
        now,
        RunFields::default(),
    ));
    let mut child = ended(f.scope, f.project, now).1;
    child.fields.parent_run_id = Some(RunId::new_v7());
    events.push(child);
    let mut written = ended(f.scope, f.project, now).1;
    written.fields.metadata = Some(BTreeMap::from([(
        "orrery_job_id".to_owned(),
        "j".to_owned(),
    )]));
    events.push(written);
    f.write(events).await;

    // Within the grace period nothing is enqueued.
    let scheduler = f.scheduler(quick());
    let first = scheduler.tick().await.unwrap();
    assert!(f.jobs(rule).await.is_empty());
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let report = scheduler.tick().await.unwrap();
    assert_eq!(report.jobs_enqueued, 5);
    assert_eq!(f.evaluated(rule).await, expected);
    let jobs = f.jobs(rule).await;
    assert!(jobs.iter().all(|j| j.priority == Priority::Interactive));
    assert!(jobs.iter().all(|j| j.rule_id == Some(rule)));

    // A restarted scheduler continues after the last page.
    let restarted = f.scheduler(quick());
    let resumed = restarted.tick().await.unwrap();
    assert_eq!(resumed.jobs_enqueued, 0);
    assert_eq!(f.jobs(rule).await.len(), 5);

    // Advance the settle cursor over the first cohort before the second
    // cohort exists. Progress must not depend on which tick did the work.
    tokio::time::sleep(Duration::from_millis(3_200)).await;
    let early_settled = restarted.tick().await.unwrap();
    assert_eq!(early_settled.jobs_enqueued, 0);

    // Two schedulers at once enqueue each new run once.
    let later = Timestamp::now();
    let mut events = Vec::new();
    for _ in 0..9 {
        let (run, event) = ended(f.scope, f.project, later);
        expected.insert(run);
        events.push(event);
    }
    // The open run ends.
    events.push(event(
        f.scope,
        f.project,
        open,
        now,
        EventKind::End,
        later,
        RunFields {
            end_time: Some(later),
            ..RunFields::default()
        },
    ));
    expected.insert(open);
    f.write(events).await;
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let (a, b) = tokio::join!(scheduler.tick(), restarted.tick());
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.jobs_enqueued + b.jobs_enqueued, 10);
    assert_eq!(f.evaluated(rule).await, expected);

    // The settle scan rescans the same runs later and enqueues nothing.
    tokio::time::sleep(Duration::from_millis(3_200)).await;
    let settled = scheduler.tick().await.unwrap();
    let scanned: u64 = [&first, &report, &resumed, &early_settled, &a, &b, &settled]
        .iter()
        .map(|tick| tick.runs_scanned)
        .sum();
    assert!(scanned >= 15, "cumulative runs scanned: {scanned}");
    assert_eq!(settled.jobs_enqueued, 0);
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.settle.received_at > later);
    assert_eq!(stored.jobs_enqueued, 15);
    assert!(stored.last_tick_at.is_some());
    assert_eq!(stored.last_error, None);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn late_updates_wait_for_the_grace_and_late_rows_are_settled() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 2, 1.0).await;
    let base = Timestamp::now();
    let clock = Arc::new(ControlledClock::new(base));
    let scheduler = f.scheduler(quick()).with_clock(clock.clone());
    let (run, end) = ended(f.scope, f.project, base);
    f.write(vec![end.clone()]).await;
    let late = base.saturating_add_micros(1_000_000);
    f.write(vec![event(
        f.scope,
        f.project,
        run,
        end.identity.start_time,
        EventKind::Update,
        late,
        RunFields {
            tags: Some(vec!["late".to_owned()]),
            ..RunFields::default()
        },
    )])
    .await;
    clock.set(base.saturating_add_micros(2_999_999));
    scheduler.tick().await.unwrap();
    assert!(
        f.jobs(rule).await.is_empty(),
        "one microsecond before eligibility"
    );
    clock.set(base.saturating_add_micros(3_000_000));
    scheduler.tick().await.unwrap();
    assert_eq!(
        f.evaluated(rule).await,
        HashSet::from([run]),
        "inclusive eligibility boundary"
    );
    clock.set(base.saturating_add_micros(3_000_001));
    scheduler.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 1);

    let before = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap()
        .fresh;
    clock.set(base.saturating_add_micros(-10_000_000));
    scheduler.tick().await.unwrap();
    let after = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap()
        .fresh;
    assert_eq!(after, before, "backward wall time must not rewind cursors");

    // Fresh already passed this receive time, but settle has not.
    let behind = base.saturating_add_micros(500_000);
    let (slow, row) = ended(f.scope, f.project, behind);
    f.write(vec![row]).await;
    clock.set(base.saturating_add_micros(3_499_999));
    scheduler.tick().await.unwrap();
    assert!(!f.evaluated(rule).await.contains(&slow));
    clock.set(base.saturating_add_micros(3_500_000));
    scheduler.tick().await.unwrap();
    assert!(f.evaluated(rule).await.contains(&slow));

    // Visibility after both cursors is outside the bounded settle guarantee.
    clock.set(base.saturating_add_micros(20_000_000));
    scheduler.tick().await.unwrap();
    let (too_late, row) = ended(f.scope, f.project, base.saturating_add_micros(4_000_000));
    f.write(vec![row]).await;
    scheduler.tick().await.unwrap();
    assert!(!f.evaluated(rule).await.contains(&too_late));
    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            base.saturating_add_micros(-10_000_000),
            base.saturating_add_micros(20_000_000),
        )
        .await
        .unwrap()
        .unwrap();
    scheduler.tick().await.unwrap();
    assert_eq!(
        f.evaluated(rule).await,
        HashSet::from([run, slow, too_late])
    );
    assert_eq!(
        f.jobs(rule).await.len(),
        3,
        "backfill retains earlier identities"
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn sampling_picks_the_runs_the_hash_picks() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 0.5).await;
    let now = Timestamp::now();
    let mut events = Vec::new();
    let mut picked = HashSet::new();
    for _ in 0..40 {
        let (run, event) = ended(f.scope, f.project, now);
        if sampled(rule, run, 0.5) {
            picked.insert(run);
        }
        events.push(event);
    }
    assert!(!picked.is_empty() && picked.len() < 40);
    f.write(events).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let scheduler = f.scheduler(SchedulerConfig {
        page_size: 7,
        ..quick()
    });
    scheduler.tick().await.unwrap();
    assert_eq!(f.evaluated(rule).await, picked);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn dataset_rules_follow_every_experiment_with_its_examples() {
    let f = Fixture::new().await;
    let dataset = f
        .meta()
        .datasets()
        .create(
            &f.scope,
            NewDataset {
                name: "d".to_owned(),
                description: None,
                data_type: DataType::Kv,
                inputs_schema: None,
                outputs_schema: None,
                transformations: None,
                metadata: serde_json::Map::new(),
            },
        )
        .await
        .unwrap();
    let mut experiments = Vec::new();
    for name in ["x1", "x2"] {
        let mut project = NewProject::named(name);
        project.experiment = Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: None,
        });
        experiments.push(
            f.meta()
                .projects()
                .create(&f.scope, project)
                .await
                .unwrap()
                .id,
        );
    }
    let rule = f.rule(RuleTarget::Dataset(dataset.id), 0, 1.0).await;
    let now = Timestamp::now();
    let mut examples = HashMap::new();
    let mut events = Vec::new();
    for experiment in &experiments {
        let (run, mut event) = ended(f.scope, *experiment, now);
        let example = ExampleId::new_v7();
        event.fields.reference_example_id = Some(example);
        examples.insert(run, (example, *experiment));
        events.push(event);
    }
    // A run of another project is not the dataset's.
    events.push(ended(f.scope, f.project, now).1);
    f.write(events).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    f.scheduler(quick()).tick().await.unwrap();
    let jobs = f.jobs(rule).await;
    assert_eq!(jobs.len(), 2);
    for job in jobs {
        let run: RunId = job.payload["run"]["id"].as_str().unwrap().parse().unwrap();
        let (example, experiment) = examples[&run];
        assert_eq!(job.payload["example"]["id"], json!(example));
        assert_eq!(job.payload["example"]["dataset_id"], json!(dataset.id));
        assert_eq!(job.experiment_id, Some(experiment));
        assert_eq!(job.priority, Priority::Experiment);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn backfills_walk_past_runs_in_chunks_resume_and_wait_for_the_queue() {
    let f = Fixture::new().await;
    // Ten runs received an hour ago, started over the hour before.
    let hour_ago = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let mut events = Vec::new();
    let mut all = HashSet::new();
    for i in 0..10_i64 {
        let received = hour_ago.saturating_add_micros(i * 1_000);
        let (run, mut event) = ended(f.scope, f.project, received);
        event.identity.start_time = hour_ago.saturating_add_micros(-i * 60_000_000);
        all.insert(run);
        events.push(event);
    }
    f.write(events).await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    // Online scans start now: they do not see the past.
    let config = SchedulerConfig {
        backfill_page: 3,
        backfill_pages: 1,
        backfill_queue_limit: 5,
        ..quick()
    };
    let scheduler = f.scheduler(config);
    scheduler.tick().await.unwrap();
    assert!(f.jobs(rule).await.is_empty());

    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            hour_ago.saturating_add_micros(-7_200_000_000),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .unwrap();
    scheduler.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 3);
    scheduler.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 6);
    // Six queued backfill jobs: past the limit, the backfill waits.
    scheduler.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 6);
    let jobs = f.jobs(rule).await;
    assert!(jobs.iter().all(|j| j.priority == Priority::Backfill));

    // A restarted scheduler with room resumes where it stopped.
    let restarted = f.scheduler(SchedulerConfig {
        backfill_queue_limit: 100,
        ..config
    });
    for _ in 0..4 {
        restarted.tick().await.unwrap();
    }
    assert_eq!(f.evaluated(rule).await, all);
    let backfill = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap()
        .backfill
        .unwrap();
    assert_eq!(backfill.status, BackfillStatus::Done);
    assert_eq!(backfill.jobs_enqueued, 10);
    assert_eq!(backfill.runs_scanned, 10);
    // A second backfill of the same runs enqueues nothing new.
    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            hour_ago.saturating_add_micros(-7_200_000_000),
            Timestamp::now(),
        )
        .await
        .unwrap();
    for _ in 0..5 {
        restarted.tick().await.unwrap();
    }
    assert_eq!(f.jobs(rule).await.len(), 10);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn one_of_several_running_schedulers_leads_and_enqueues() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let config = SchedulerConfig {
        tick_interval: Duration::from_millis(100),
        leader_retry: Duration::from_millis(100),
        ..quick()
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let runners: Vec<_> = (0..3)
        .map(|_| tokio::spawn(f.scheduler(config).run(stopped.clone())))
        .collect();
    let mut expected = HashSet::new();
    for _ in 0..5 {
        let mut events = Vec::new();
        for _ in 0..4 {
            let (run, event) = ended(f.scope, f.project, Timestamp::now());
            expected.insert(run);
            events.push(event);
        }
        f.write(events).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let mut found = HashSet::new();
    for _ in 0..50 {
        found = f.evaluated(rule).await;
        if found == expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(found, expected);
    stop.send(true).unwrap();
    for runner in runners {
        tokio::time::timeout(Duration::from_secs(10), runner)
            .await
            .unwrap()
            .unwrap();
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn backfill_keeps_examples_beyond_the_online_experiment_limit() {
    let f = Fixture::new().await;
    let dataset = f
        .meta()
        .datasets()
        .create(
            &f.scope,
            NewDataset {
                name: "old-experiment".to_owned(),
                description: None,
                data_type: DataType::Kv,
                inputs_schema: None,
                outputs_schema: None,
                transformations: None,
                metadata: serde_json::Map::new(),
            },
        )
        .await
        .unwrap();
    let mut oldest = None;
    for i in 0..=orrery_core::rule::MAX_DATASET_EXPERIMENTS {
        let mut project = NewProject::named(format!("experiment-{i}"));
        project.experiment = Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: None,
        });
        let project = f.meta().projects().create(&f.scope, project).await.unwrap();
        oldest.get_or_insert(project.id);
    }
    let oldest = oldest.unwrap();
    let online = f
        .meta()
        .projects()
        .experiments_of(
            &f.scope,
            dataset.id,
            orrery_core::rule::MAX_DATASET_EXPERIMENTS,
        )
        .await
        .unwrap();
    assert!(!online.contains(&oldest));
    let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let (_, mut event) = ended(f.scope, oldest, past);
    let example = ExampleId::new_v7();
    event.fields.reference_example_id = Some(example);
    f.write(vec![event]).await;
    let rule = f.rule(RuleTarget::Dataset(dataset.id), 0, 1.0).await;
    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            past.saturating_add_micros(-2_000_000),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let report = f
        .scheduler(SchedulerConfig {
            backfill_pages: 1,
            ..quick()
        })
        .tick()
        .await
        .unwrap();
    assert_eq!(report.failed, 0);
    let jobs = f.jobs(rule).await;
    assert_eq!(jobs.len(), 1);
    let actual = (
        jobs[0].payload.get("example").cloned().unwrap_or_default(),
        jobs[0].experiment_id,
    );
    f.drop().await;
    assert_eq!(actual.0["id"], json!(example));
    assert_eq!(actual.0["dataset_id"], json!(dataset.id));
    assert_eq!(actual.1, Some(oldest));
}

#[tokio::test]
#[ignore = "needs containers: just security limits"]
async fn lim043_backfill_default_and_lowered_page_and_queue_boundaries() {
    for (page, cap) in [(200, 2000), (3, 6)] {
        let f = Fixture::new().await;
        let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
        let events = (0..=cap)
            .map(|i| {
                let (_, mut event) = ended(f.scope, f.project, past);
                event.identity.start_time = past.saturating_add_micros(i);
                event
            })
            .collect();
        f.write(events).await;
        let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
        let config = SchedulerConfig {
            backfill_page: page,
            backfill_pages: 1,
            backfill_queue_limit: u64::try_from(cap).unwrap(),
            ..quick()
        };
        let scheduler = f.scheduler(config);
        scheduler.tick().await.unwrap();
        assert!(f.jobs(rule).await.is_empty());
        f.meta()
            .evaluator_rules()
            .start_backfill(
                &f.scope,
                rule,
                past.saturating_add_micros(-1),
                Timestamp::now(),
            )
            .await
            .unwrap()
            .unwrap();
        for step in 1..=cap / i64::from(page) {
            scheduler.tick().await.unwrap();
            assert_eq!(
                f.jobs(rule).await.len(),
                usize::try_from(step * i64::from(page)).unwrap()
            );
        }
        let before = f.jobs(rule).await;
        scheduler.tick().await.unwrap();
        assert_eq!(
            f.jobs(rule).await,
            before,
            "the first job beyond the cap stays unqueued"
        );
        f.queue.cancel(&f.scope, before[0].id).await.unwrap();
        scheduler.tick().await.unwrap();
        assert_eq!(f.jobs(rule).await.len(), usize::try_from(cap + 1).unwrap());
        f.drop().await;
    }
}

#[test]
fn lim043_default_scheduler_pages_and_timers() {
    let config = SchedulerConfig::default();
    assert_eq!(config.page_size, 500);
    assert_eq!(config.backfill_page, 200);
    assert_eq!(config.backfill_queue_limit, 2000);
    assert_eq!(config.tick_interval, Duration::from_secs(2));
    assert_eq!(config.settle_horizon, Duration::from_secs(120));
    assert_eq!(orrery_core::rule::MAX_DATASET_EXPERIMENTS, 1000);
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim043_scan_pages_default_and_lowered_retain_the_next_run() {
    for page in [500, 3] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
        let rows: Vec<_> = (0..=page)
            .map(|_| ended(f.scope, f.project, Timestamp::now()).1)
            .collect();
        f.write(rows).await;
        let scheduler = f.scheduler(SchedulerConfig {
            page_size: page,
            max_pages: 1,
            ..SchedulerConfig::default()
        });
        scheduler.tick().await.unwrap();
        assert_eq!(f.jobs(rule).await.len(), page as usize);
        scheduler.tick().await.unwrap();
        assert_eq!(f.evaluated(rule).await.len(), page as usize + 1);
        scheduler.tick().await.unwrap();
        assert_eq!(f.jobs(rule).await.len(), page as usize + 1);
        f.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim043_settle_horizon_default_and_lowered_cursor_bounds() {
    for seconds in [120, 3] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
        // Seed explicit historical cursors, not a claim that PostgreSQL time advanced.
        sqlx::query("UPDATE evaluator_rules SET watermark = now(), settle_watermark = now() - interval '300 seconds' WHERE id = $1")
            .bind(rule.as_uuid()).execute(f.meta().pool()).await.unwrap();
        let now = Timestamp::now();
        let (older, old) = ended(
            f.scope,
            f.project,
            now.saturating_add_micros(-(seconds + 1) * 1_000_000),
        );
        let (younger, young) = ended(
            f.scope,
            f.project,
            now.saturating_add_micros(-(seconds - 1) * 1_000_000),
        );
        f.write(vec![old, young]).await;
        let scheduler = f.scheduler(SchedulerConfig {
            settle_horizon: Duration::from_secs(u64::try_from(seconds).unwrap()),
            ..SchedulerConfig::default()
        });
        scheduler.tick().await.unwrap();
        assert_eq!(f.evaluated(rule).await, HashSet::from([older]));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        scheduler.tick().await.unwrap();
        assert_eq!(f.evaluated(rule).await, HashSet::from([older, younger]));
        f.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim043_running_scheduler_default_and_lowered_tick() {
    for interval in [Duration::from_secs(2), Duration::from_millis(100)] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let scheduler = tokio::spawn(
            f.scheduler(SchedulerConfig {
                tick_interval: interval,
                ..SchedulerConfig::default()
            })
            .run(stopped),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while f
            .meta()
            .evaluator_rules()
            .get(&f.scope, rule)
            .await
            .unwrap()
            .unwrap()
            .last_tick_at
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let began = std::time::Instant::now();
        let (id, row) = ended(f.scope, f.project, Timestamp::now());
        f.write(vec![row]).await;
        while f.jobs(rule).await.is_empty() {
            assert!(began.elapsed() < interval + Duration::from_secs(3));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(began.elapsed() >= interval.saturating_sub(Duration::from_millis(300)));
        assert_eq!(f.evaluated(rule).await, HashSet::from([id]));
        stop.send(true).unwrap();
        scheduler.await.unwrap();
        f.drop().await;
    }
}

#[derive(Debug)]
struct ControlledClock {
    wall: AtomicI64,
    monotonic: AtomicU64,
    step: AtomicU64,
}

impl ControlledClock {
    fn new(now: Timestamp) -> Self {
        Self {
            wall: AtomicI64::new(now.as_micros()),
            monotonic: AtomicU64::new(0),
            step: AtomicU64::new(0),
        }
    }
    fn set(&self, now: Timestamp) {
        self.wall.store(now.as_micros(), Ordering::SeqCst);
    }
}
impl SchedulerClock for ControlledClock {
    fn wall(&self) -> Timestamp {
        Timestamp::from_micros(self.wall.load(Ordering::SeqCst))
    }
    fn monotonic(&self) -> Duration {
        Duration::from_secs(
            self.monotonic
                .fetch_add(self.step.load(Ordering::SeqCst), Ordering::SeqCst),
        )
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn monotonic_budget_keeps_backlogged_rules_fair_across_wall_skew() {
    let f = Fixture::new().await;
    let first = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let second = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let base = Timestamp::now();
    let (run, row) = ended(f.scope, f.project, base);
    f.write(vec![row]).await;
    let clock = Arc::new(ControlledClock::new(base.saturating_add_micros(10_000_000)));
    clock.step.store(1, Ordering::SeqCst);
    let scheduler = f
        .scheduler(SchedulerConfig {
            tick_budget: Duration::from_secs(2),
            ..quick()
        })
        .with_clock(clock.clone());
    assert_eq!(scheduler.tick().await.unwrap().rules, 1);
    let first_jobs = f.jobs(first).await.len();
    let second_jobs = f.jobs(second).await.len();
    assert_eq!(
        first_jobs + second_jobs,
        1,
        "one rule waits for the next tick"
    );
    // Wall time moves backward, while monotonic elapsed budget stays intact.
    clock.set(base.saturating_add_micros(5_000_000));
    assert_eq!(scheduler.tick().await.unwrap().rules, 1);
    assert_eq!(f.evaluated(first).await, HashSet::from([run]));
    assert_eq!(f.evaluated(second).await, HashSet::from([run]));
    f.drop().await;
}

/// Makes `rule`'s scans fail: its evaluator names a revision that does not exist.
async fn break_rule(f: &Fixture, rule: RuleId) {
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE evaluators SET revision = 99 WHERE id = $1")
        .bind(stored.evaluator_id.as_uuid())
        .execute(f.meta().pool())
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tick_counts_its_runs_and_goes_on_past_a_failing_rule() {
    let f = Fixture::new().await;
    let healthy = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let broken = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    break_rule(&f, broken).await;
    let base = Timestamp::now();
    let events = (0..3).map(|_| ended(f.scope, f.project, base).1).collect();
    f.write(events).await;
    let clock = Arc::new(ControlledClock::new(base.saturating_add_micros(1_000_000)));
    let report = f.scheduler(quick()).with_clock(clock).tick().await.unwrap();
    assert_eq!(
        report,
        TickReport {
            rules: 2,
            failed: 1,
            runs_scanned: 3,
            jobs_enqueued: 3,
            ..TickReport::default()
        }
    );
    assert_eq!(f.jobs(healthy).await.len(), 3);
    assert!(f.jobs(broken).await.is_empty());
    assert_eq!(f.stored(healthy).await.last_error, None);
    assert!(f.stored(broken).await.last_error.is_some());
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tick_reports_what_a_backfill_read_and_enqueued() {
    let f = Fixture::new().await;
    let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let events = (0..3_i64)
        .map(|i| ended(f.scope, f.project, past.saturating_add_micros(i)).1)
        .collect();
    f.write(events).await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            past.saturating_add_micros(-7_200_000_000),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .unwrap();
    let report = f
        .scheduler(SchedulerConfig {
            backfill_page: 10,
            backfill_pages: 1,
            ..quick()
        })
        .tick()
        .await
        .unwrap();
    assert_eq!(report.backfill_runs, 3);
    assert_eq!(report.backfill_jobs, 3);
    assert_eq!(report.jobs_enqueued, 0);
    assert_eq!(f.jobs(rule).await.len(), 3);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_grace_of_the_settle_horizon_leaves_no_settle_scan() {
    let f = Fixture::new().await;
    // quick() has a settle horizon of 3 s: grace reaches it exactly.
    let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
    let settle_before = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap()
        .settle;
    let base = Timestamp::now();
    let (run, row) = ended(f.scope, f.project, base);
    f.write(vec![row]).await;
    let clock = Arc::new(ControlledClock::new(base.saturating_add_micros(5_000_000)));
    let report = f.scheduler(quick()).with_clock(clock).tick().await.unwrap();
    assert_eq!(f.evaluated(rule).await, HashSet::from([run]));
    assert_eq!(report.runs_scanned, 1, "only the fresh scan read the run");
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.settle, settle_before);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_page_that_is_not_full_moves_the_cursor_to_the_end_of_the_window() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let base = Timestamp::now();
    f.write(vec![ended(f.scope, f.project, base).1]).await;
    let until = base.saturating_add_micros(1_000_000);
    let report = f
        .scheduler(SchedulerConfig {
            page_size: 2,
            max_pages: 1,
            ..quick()
        })
        .with_clock(Arc::new(ControlledClock::new(until)))
        .tick()
        .await
        .unwrap();
    assert_eq!(report.runs_scanned, 1);
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.fresh, RuleCursor::at(until));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_tick_reports_the_watermark_lag_in_whole_seconds() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let clock = Arc::new(ControlledClock::new(Timestamp::now()));
    let scheduler = f.scheduler(quick()).with_clock(clock.clone());
    // The gauge is one per process: another test's tick can land between
    // this tick and the read, so each attempt measures its own lag again.
    let mut last = 0;
    for _ in 0..50 {
        let fresh = f
            .meta()
            .evaluator_rules()
            .get(&f.scope, rule)
            .await
            .unwrap()
            .unwrap()
            .fresh;
        clock.set(fresh.received_at.saturating_add_micros(7_200_500_000));
        scheduler.tick().await.unwrap();
        last = metrics().rule_watermark_lag.get();
        if last == 7_200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(last, 7_200);
    f.drop().await;
}

/// The fields of every "rule scheduler tick" event while it is the subscriber.
#[derive(Clone, Default)]
struct TickLog(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl TickLog {
    fn events(&self) -> Vec<BTreeMap<String, String>> {
        self.0.lock().unwrap().clone()
    }

    /// Waits for an event `wanted` accepts.
    async fn wait_for(
        &self,
        wanted: impl Fn(&BTreeMap<String, String>) -> bool,
    ) -> BTreeMap<String, String> {
        for _ in 0..800 {
            if let Some(event) = self.events().into_iter().find(&wanted) {
                return event;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no such rule scheduler tick event: {:?}", self.events());
    }
}

struct Fields(BTreeMap<String, String>);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for TickLog {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        if fields.0.get("message").map(String::as_str) == Some("rule scheduler tick") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Waits until `rule`'s last tick changes `ticks` times.
async fn wait_for_ticks(f: &Fixture, rule: RuleId, mut ticks: u32) {
    let last_tick = || async {
        f.meta()
            .evaluator_rules()
            .get(&f.scope, rule)
            .await
            .unwrap()
            .unwrap()
            .last_tick_at
    };
    let mut seen = last_tick().await;
    for _ in 0..800 {
        let now = last_tick().await;
        if now.is_some() && now != seen {
            seen = now;
            ticks -= 1;
            if ticks == 0 {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the rule scheduler stopped ticking");
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_run_loop_logs_only_ticks_that_did_something_or_failed() {
    // The default runtime of tokio::test runs every task on this thread,
    // so this subscriber sees the run loop's events.
    let log = TickLog::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let runner = tokio::spawn(
        f.scheduler(SchedulerConfig {
            tick_interval: Duration::from_millis(20),
            leader_retry: Duration::from_millis(20),
            ..quick()
        })
        .run(stopped),
    );

    // An idle tick logs nothing.
    wait_for_ticks(&f, rule, 2).await;
    assert_eq!(log.events(), Vec::new());

    // Online jobs alone.
    f.write(vec![ended(f.scope, f.project, Timestamp::now()).1])
        .await;
    let online = log
        .wait_for(|event| event.get("jobs").map(String::as_str) != Some("0"))
        .await;
    assert_eq!(online["jobs"], "1");
    assert_eq!(online["backfill_jobs"], "0");
    assert_eq!(online["failed"], "0");

    // Backfill jobs alone.
    let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
    f.write(vec![ended(f.scope, f.project, past).1]).await;
    f.meta()
        .evaluator_rules()
        .start_backfill(
            &f.scope,
            rule,
            past.saturating_add_micros(-3_600_000_000),
            Timestamp::now(),
        )
        .await
        .unwrap()
        .unwrap();
    let backfill = log
        .wait_for(|event| event.get("backfill_jobs").map(String::as_str) != Some("0"))
        .await;
    assert_eq!(backfill["backfill_jobs"], "1");
    assert_eq!(backfill["jobs"], "0");
    assert_eq!(backfill["failed"], "0");

    // A failed scan with nothing enqueued.
    break_rule(&f, rule).await;
    let failed = log
        .wait_for(|event| event.get("failed").map(String::as_str) != Some("0"))
        .await;
    assert_eq!(failed["failed"], "1");
    assert_eq!(failed["jobs"], "0");
    assert_eq!(failed["backfill_jobs"], "0");

    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), runner)
        .await
        .unwrap()
        .unwrap();
    f.drop().await;
}
