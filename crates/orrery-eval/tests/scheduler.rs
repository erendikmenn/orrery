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
    // A child of a stored run: never a root to the default filter. (One
    // whose parent never arrived is, once its trace settles: ADR 0041.)
    let (parent, parent_event) = ended(f.scope, f.project, now);
    let mut parent_event = parent_event;
    parent_event.fields.metadata = Some(BTreeMap::from([(
        "orrery_job_id".to_owned(),
        "parent".to_owned(),
    )]));
    events.push(parent_event);
    let mut child = ended(f.scope, f.project, now).1;
    child.identity.trace_id = TraceId::from_uuid(parent.as_uuid());
    child.fields.parent_run_id = Some(parent);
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
#[ignore = "needs containers: just test-integration"]
async fn a_backfill_steps_past_an_experiment_deleted_under_it() {
    let f = Fixture::new().await;
    let dataset = f
        .meta()
        .datasets()
        .create(
            &f.scope,
            NewDataset {
                name: "walked".to_owned(),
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
    for i in 0..3 {
        let mut project = NewProject::named(format!("walked-{i}"));
        project.experiment = Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: None,
        });
        experiments.push(f.meta().projects().create(&f.scope, project).await.unwrap());
    }
    experiments.sort_by_key(|project| project.id);
    let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let mut events = Vec::new();
    let mut runs = Vec::new();
    // Each experiment's runs start before the one's before it, so a cursor
    // carried past a deleted experiment would skip all of the next one's.
    for (index, experiment) in experiments.iter().rev().enumerate() {
        let mut of_experiment = HashSet::new();
        let first = past.saturating_add_micros(i64::try_from(index).unwrap() * 10_000_000);
        for i in 0..2 {
            let (run, mut event) = ended(f.scope, experiment.id, first.saturating_add_micros(i));
            event.fields.reference_example_id = Some(ExampleId::new_v7());
            of_experiment.insert(run);
            events.push(event);
        }
        runs.push(of_experiment);
    }
    runs.reverse();
    f.write(events).await;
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
    let scheduler = f.scheduler(SchedulerConfig {
        backfill_page: 1,
        backfill_pages: 1,
        ..quick()
    });
    // Walk until the cursor points into the second experiment, then delete
    // that experiment under it.
    let rule_row = || async {
        f.meta()
            .evaluator_rules()
            .get(&f.scope, rule)
            .await
            .unwrap()
    };
    for _ in 0..8 {
        scheduler.tick().await.unwrap();
        let backfill = rule_row().await.unwrap().backfill.unwrap();
        if backfill.project_id == Some(experiments[1].id) && backfill.cursor.is_some() {
            break;
        }
    }
    let position = rule_row().await.unwrap().backfill.unwrap();
    assert_eq!(position.project_id, Some(experiments[1].id));
    assert!(position.cursor.is_some());
    f.meta()
        .projects()
        .delete(&f.scope, experiments[1].id)
        .await
        .unwrap();

    for _ in 0..6 {
        assert_eq!(scheduler.tick().await.unwrap().failed, 0);
    }
    let stored = rule_row().await.unwrap();
    let backfill = stored.backfill.as_ref().unwrap();
    let last_error = stored.last_error.clone();
    let enabled = stored.enabled;
    let status = backfill.status;
    let stop_reason = backfill.stop_reason.clone();
    let evaluated = f.evaluated(rule).await;
    let jobs = f.jobs(rule).await;
    f.drop().await;
    assert_eq!(status, BackfillStatus::Done);
    // Only the deletion of the rule's own target stops a backfill short.
    assert_eq!(stop_reason, None);
    assert_eq!(last_error, None);
    assert!(enabled, "a rule of a live dataset stays enabled");
    // Everything of the live experiments, and of the deleted one only what
    // the walk read before the deletion.
    let live: HashSet<RunId> = runs[0].union(&runs[2]).copied().collect();
    assert!(live.is_subset(&evaluated));
    assert_eq!(evaluated.difference(&live).count(), 1);
    assert!(jobs.iter().all(|job| job.payload.get("example").is_some()));
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_dataset_rule_outlives_a_deleted_experiment_and_scans_only_the_live_ones() {
    let f = Fixture::new().await;
    let dataset = f
        .meta()
        .datasets()
        .create(
            &f.scope,
            NewDataset {
                name: "followed".to_owned(),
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
    for i in 0..2 {
        let mut project = NewProject::named(format!("followed-{i}"));
        project.experiment = Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: None,
        });
        experiments.push(f.meta().projects().create(&f.scope, project).await.unwrap());
    }
    let rule = f.rule(RuleTarget::Dataset(dataset.id), 0, 1.0).await;
    f.meta()
        .projects()
        .delete(&f.scope, experiments[0].id)
        .await
        .unwrap();
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap();
    assert!(stored.unwrap().enabled);

    // A run in flight in the deleted experiment, and one in the live one.
    let received = Timestamp::now();
    let (_, gone) = ended(f.scope, experiments[0].id, received);
    let (kept, live) = ended(f.scope, experiments[1].id, received);
    f.write(vec![gone, live]).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let report = f.scheduler(quick()).tick().await.unwrap();
    let stored = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap();
    let last_error = stored.unwrap().last_error;
    let evaluated = f.evaluated(rule).await;
    f.drop().await;
    assert_eq!(report.failed, 0);
    assert_eq!(last_error, None);
    assert_eq!(evaluated, HashSet::from([kept]));
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleting_an_experiment_leaves_the_same_named_one_of_another_workspace_scanned() {
    let mut f = Fixture::new().await;
    let mine = f.scope;
    let tenant = f.pg.meta.ensure_local_tenant().await.unwrap();
    let theirs = f.meta().workspaces();
    let theirs = theirs
        .create(tenant.organization.id, "theirs")
        .await
        .unwrap();
    #[allow(clippy::disallowed_methods)]
    let theirs = theirs.scope();
    let mut targets = Vec::new();
    for scope in [mine, theirs] {
        f.scope = scope;
        let dataset = NewDataset {
            name: "same-dataset".to_owned(),
            description: None,
            data_type: DataType::Kv,
            inputs_schema: None,
            outputs_schema: None,
            transformations: None,
            metadata: serde_json::Map::new(),
        };
        let dataset = f.meta().datasets().create(&scope, dataset).await.unwrap();
        let mut project = NewProject::named("same-experiment");
        project.experiment = Some(ExperimentDataset {
            dataset_id: dataset.id,
            version: None,
        });
        let experiment = f.meta().projects().create(&scope, project).await.unwrap();
        let rule = f.rule(RuleTarget::Dataset(dataset.id), 0, 1.0).await;
        targets.push((experiment.id, rule));
    }
    let ((my_experiment, my_rule), (their_experiment, their_rule)) = (targets[0], targets[1]);
    f.meta()
        .projects()
        .delete(&mine, my_experiment)
        .await
        .unwrap();

    let received = Timestamp::now();
    let (_, gone) = ended(mine, my_experiment, received);
    let (kept, live) = ended(theirs, their_experiment, received);
    f.scope = mine;
    f.write(vec![gone]).await;
    f.scope = theirs;
    f.write(vec![live]).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let report = f.scheduler(quick()).tick().await.unwrap();
    let enabled = |scope, rule| {
        let meta = f.pg.meta.clone();
        async move {
            let rules = meta.evaluator_rules();
            rules.get(&scope, rule).await.unwrap().unwrap().enabled
        }
    };
    let (their_enabled, my_enabled) = (
        enabled(theirs, their_rule).await,
        enabled(mine, my_rule).await,
    );
    let evaluated = f.evaluated(their_rule).await;
    f.scope = mine;
    let mine_evaluated = f.evaluated(my_rule).await;
    f.drop().await;
    assert_eq!(report.failed, 0);
    assert!(their_enabled && my_enabled);
    assert_eq!(evaluated, HashSet::from([kept]));
    assert_eq!(mine_evaluated, HashSet::new());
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_backfill_over_compacted_jobs_enqueues_nothing_and_keeps_the_counts() {
    let f = Fixture::new().await;
    let past = Timestamp::now().saturating_add_micros(-3_600_000_000);
    let events = (0..4)
        .map(|i| {
            let (_, mut event) = ended(f.scope, f.project, past);
            event.identity.start_time = past.saturating_add_micros(i);
            event
        })
        .collect();
    f.write(events).await;
    let rule = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let scheduler = f.scheduler(quick());
    let backfill = || async {
        f.meta()
            .evaluator_rules()
            .start_backfill(
                &f.scope,
                rule,
                past.saturating_add_micros(-1),
                Timestamp::now(),
            )
            .await
            .unwrap();
        for _ in 0..5 {
            scheduler.tick().await.unwrap();
        }
    };
    backfill().await;
    let jobs = f.jobs(rule).await;
    assert_eq!(jobs.len(), 4);
    // Two succeeded with usage, one failed without an LLM call, one
    // cancelled.
    let pool = f.pg.meta.pool();
    for (job, status, calls) in [
        (&jobs[0], "succeeded", 1),
        (&jobs[1], "succeeded", 2),
        (&jobs[2], "failed", 0),
    ] {
        sqlx::query(
            "UPDATE jobs SET status = $2, finished_at = now(), llm_calls = $3, \
             prompt_tokens = 10 * $3, completion_tokens = 3 * $3, \
             last_error = CASE WHEN $2 = 'failed' THEN 'judge refused' END WHERE id = $1",
        )
        .bind(job.id.as_uuid())
        .bind(status)
        .bind(calls)
        .execute(pool)
        .await
        .unwrap();
    }
    f.queue.cancel(&f.scope, jobs[3].id).await.unwrap();
    let usage = || async {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT sum(prompt_tokens)::bigint, sum(completion_tokens)::bigint, \
             sum(llm_calls)::bigint FROM job_audit WHERE workspace_id = $1 AND rule_id = $2",
        )
        .bind(f.scope.workspace_id().as_uuid())
        .bind(rule.as_uuid())
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let stats = f.queue.rule_stats(&f.scope, rule).await.unwrap();
    assert_eq!((stats.succeeded, stats.failed, stats.cancelled), (2, 1, 1));
    assert_eq!(stats.last_error.as_deref(), Some("judge refused"));
    assert_eq!(usage().await, (30, 9, 3));

    let before = Timestamp::parse("2100-01-01T00:00:00Z").unwrap();
    assert_eq!(f.queue.compact_before(before, 500).await.unwrap(), 4);
    // The counts and the usage stay; the failure's text went with its detail.
    let compacted = f.queue.rule_stats(&f.scope, rule).await.unwrap();
    assert_eq!(
        compacted,
        orrery_queue::RuleJobStats {
            last_error: None,
            last_error_at: None,
            ..stats
        }
    );
    assert_eq!(usage().await, (30, 9, 3));

    // A second backfill over the same runs finds every key taken: nothing
    // runs again, the failed and cancelled ones included.
    backfill().await;
    let walked = f
        .meta()
        .evaluator_rules()
        .get(&f.scope, rule)
        .await
        .unwrap()
        .unwrap()
        .backfill
        .unwrap();
    assert_eq!(
        (walked.status, walked.runs_scanned, walked.jobs_enqueued),
        (BackfillStatus::Done, 4, 0)
    );
    assert!(f.jobs(rule).await.is_empty());
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM jobs), (SELECT count(*) FROM job_receipts WHERE compacted)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(rows, (0, 4));
    assert_eq!(f.queue.rule_stats(&f.scope, rule).await.unwrap(), compacted);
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

/// Scans of different rules do not wait for each other (the volume lane's
/// late settle passes: with 16 active rules and a loaded store a tick took up
/// to 8 s, so a late-visible run was evaluated 128 s after it arrived). Here
/// the rule of one workspace is held, as a slow scan would hold it, and the
/// rule of another workspace is still scanned in the same tick.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_slow_rule_does_not_hold_another_workspaces_rule_in_a_tick() {
    let f = Fixture::new().await;
    // The other workspace, with its own project, evaluator and rule.
    let name = format!("ws-{}", uuid::Uuid::now_v7().simple());
    let org = f.meta().organizations().create(&name).await.unwrap();
    let workspace = f.meta().workspaces().create(org.id, &name).await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = workspace.scope();
    let project = f
        .meta()
        .projects()
        .create(&scope, NewProject::named("p"))
        .await
        .unwrap()
        .id;
    let config: EvaluatorConfig = serde_json::from_value(json!({"kind": "code", "config": {
        "source": "def evaluate(run, example):\n    return {'score': 1}\n"}}))
    .unwrap();
    let evaluator = f
        .meta()
        .evaluators()
        .create(
            &scope,
            &EvaluatorWrite {
                name: "e".to_owned(),
                description: None,
                config,
                provider_credential_id: None,
                feedback_keys: vec!["k".to_owned()],
            },
        )
        .await
        .unwrap()
        .id;
    let other = f
        .meta()
        .evaluator_rules()
        .create(
            &scope,
            &RuleWrite {
                name: "r".to_owned(),
                evaluator_id: evaluator,
                enabled: true,
                target: RuleTarget::Project(project),
                filter: None,
                sampling_rate: 1.0,
                grace_seconds: 0,
            },
        )
        .await
        .unwrap()
        .id;
    // The least recently scanned rule comes first: `other` is scanned once, so
    // `held`, never scanned, comes first in the next tick.
    let base = Timestamp::now();
    let clock = Arc::new(ControlledClock::new(base));
    let scheduler = Arc::new(f.scheduler(quick()).with_clock(clock.clone()));
    assert_eq!(scheduler.tick().await.unwrap().rules, 1);
    let held = f.rule(RuleTarget::Project(f.project), 0, 1.0).await;
    let received = base.saturating_add_micros(5_000_000);
    let (run, row) = ended(f.scope, f.project, received);
    f.write(vec![row]).await;
    let (other_run, other_row) = ended(scope, project, received);
    f.ch.storage
        .write(WriteBatch::of_events(scope, vec![other_row]))
        .await
        .unwrap();
    clock.set(base.saturating_add_micros(6_000_000));
    let mut lock = f.meta().pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM evaluator_rules WHERE id = $1 FOR UPDATE")
        .bind(held.as_uuid())
        .execute(&mut *lock)
        .await
        .unwrap();
    let tick = tokio::spawn({
        let scheduler = Arc::clone(&scheduler);
        async move { scheduler.tick().await }
    });
    let filter = JobFilter {
        rule_id: Some(other),
        ..JobFilter::default()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let jobs = loop {
        let page = f.queue.list(&scope, &filter, 10, None).await.unwrap();
        if !page.items.is_empty() {
            break page.items;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the held rule's scan kept the other workspace's rule waiting"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].payload["run"]["id"].as_str(),
        Some(other_run.to_string().as_str())
    );
    assert!(f.jobs(held).await.is_empty());
    lock.rollback().await.unwrap();
    let report = tick.await.unwrap().unwrap();
    assert_eq!(
        (report.rules, report.failed, report.jobs_enqueued),
        (2, 0, 2)
    );
    assert_eq!(f.evaluated(held).await, HashSet::from([run]));
    f.drop().await;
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
    // tracing caches whether a callsite is enabled when it is first hit, and
    // while one dispatcher is registered it asks only the hitting thread's.
    // A test on another thread whose scheduler logs a tick first would then
    // disable the tick event here too. A second registered dispatcher makes
    // tracing ask every dispatcher, this subscriber included.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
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

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_default_rule_reaches_a_killed_agents_run_once_its_trace_settles() {
    // ADR 0041: the run whose parent never arrived is a root to the
    // default filter once its rootless trace is quiet for the settle
    // horizon, through the pass that stays that far behind.
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 1, 1.0).await;
    let now = Timestamp::now();
    let mut orphan = ended(f.scope, f.project, now);
    orphan.1.fields.parent_run_id = Some(RunId::new_v7());
    // An ended run under it, whose parent is stored: never a root.
    let (inner, mut under) = ended(f.scope, f.project, now);
    under.identity.trace_id = orphan.1.identity.trace_id;
    under.fields.parent_run_id = Some(orphan.0);
    f.write(vec![orphan.1, under]).await;

    let scheduler = f.scheduler(quick());
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    scheduler.tick().await.unwrap();
    // Past the grace, not yet settled: no job.
    assert!(f.jobs(rule).await.is_empty());
    tokio::time::sleep(Duration::from_millis(3_200)).await;
    let report = scheduler.tick().await.unwrap();
    assert_eq!(report.jobs_enqueued, 1);
    let evaluated = f.evaluated(rule).await;
    assert_eq!(evaluated, HashSet::from([orphan.0]));
    assert!(!evaluated.contains(&inner));
    // Later ticks enqueue it no more.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    scheduler.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 1);
    f.drop().await;
}

// K6 / ADR 0041 review: a full orphan-only page must not advance past its
// unscanned tail, including a continuation exactly at the window's upper bound.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn an_orphan_page_resumes_at_the_upper_receive_bound_after_restart() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
    let received = Timestamp::now().saturating_add_micros(1_000_000);
    let start = received.saturating_add_micros(-1_000_000);
    let trace = TraceId::new_v7();
    let missing_parent = RunId::new_v7();
    let mut expected = Vec::new();
    let mut events = Vec::new();
    for index in 1..=501_u128 {
        // Native ClickHouse UUID order differs from the byte order these
        // high/low halves require; the scan must keep the latter.
        let id = RunId::from_uuid(uuid::Uuid::from_u128((index << 64) | (502 - index)));
        let (_, mut row) = ended(f.scope, f.project, received);
        row.identity.run_id = id;
        row.identity.trace_id = trace;
        row.fields.parent_run_id = Some(missing_parent);
        expected.push(id);
        events.push(row);
    }
    f.write(events).await;
    let clock = Arc::new(ControlledClock::new(
        received.saturating_add_micros(3_000_000),
    ));
    let config = SchedulerConfig {
        page_size: 500,
        max_pages: 1,
        ..quick()
    };
    let scheduler = f.scheduler(config).with_clock(clock.clone());
    scheduler.tick().await.unwrap();
    assert_eq!(
        f.evaluated(rule).await,
        expected[..500].iter().copied().collect()
    );
    let first = f.stored(rule).await.fresh;
    assert_eq!(first.received_at, received);
    assert_eq!(
        first.last,
        Some((start, expected[499])),
        "a full orphan page must retain its concrete continuation instead of skipping its tail"
    );
    let restarted = f.scheduler(config).with_clock(clock);
    restarted.tick().await.unwrap();
    assert_eq!(f.evaluated(rule).await, expected.iter().copied().collect());
    assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
    restarted.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), 501);
    f.drop().await;
}

// K6 / ADR 0041: the slower stream limits the committed prefix; rows
// already fetched beyond it must not be enqueued ahead of that prefix.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_joins_mixed_stream_frontiers_without_skipping_or_early_jobs() {
    for (roots, orphans, page, first_times, concrete) in [
        (vec![2, 8], vec![3, 4], 2, vec![2, 3, 4], Some(4)),
        (vec![2, 4], vec![3, 8], 2, vec![2, 3, 4], Some(4)),
        (vec![8], vec![3, 4], 2, vec![3, 4], Some(4)),
        (vec![2, 8], vec![3, 4], 3, vec![2, 3, 4, 8], None),
    ] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
        let base = Timestamp::now().saturating_add_micros(1_000_000);
        let mut ids = HashMap::new();
        let mut starts = HashMap::new();
        let mut events = Vec::new();
        for (times, parented) in [(&roots, false), (&orphans, true)] {
            for time in times {
                let received = base.saturating_add_micros(*time);
                let (id, mut row) = ended(f.scope, f.project, received);
                if parented {
                    row.fields.parent_run_id = Some(RunId::new_v7());
                }
                ids.insert(*time, id);
                starts.insert(*time, row.identity.start_time);
                events.push(row);
            }
        }
        f.write(events).await;
        let until = base.saturating_add_micros(10);
        let clock = Arc::new(ControlledClock::new(until.saturating_add_micros(3_000_000)));
        let config = SchedulerConfig {
            page_size: page,
            max_pages: 1,
            ..quick()
        };
        f.scheduler(config)
            .with_clock(clock.clone())
            .tick()
            .await
            .unwrap();
        assert_eq!(
            f.evaluated(rule).await,
            first_times.iter().map(|time| ids[time]).collect(),
        );
        let cursor = f.stored(rule).await.fresh;
        if let Some(time) = concrete {
            assert_eq!(
                cursor,
                RuleCursor {
                    received_at: base.saturating_add_micros(time),
                    last: Some((starts[&time], ids[&time])),
                }
            );
        } else {
            assert_eq!(cursor, RuleCursor::at(until));
        }
        let restarted = f.scheduler(config).with_clock(clock);
        for _ in 0..3 {
            restarted.tick().await.unwrap();
        }
        assert_eq!(f.evaluated(rule).await, ids.values().copied().collect());
        assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(until));
        f.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_filters_pending_and_empty_job_markers_before_limiting() {
    for eligible in [0_usize, 3] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
        let received = Timestamp::now().saturating_add_micros(1_000_000);
        let trace = TraceId::new_v7();
        let missing = RunId::new_v7();
        let mut events = Vec::new();
        let mut expected = HashSet::new();
        for index in 0..1002 + eligible {
            let (id, mut row) = ended(f.scope, f.project, received);
            row.identity.trace_id = trace;
            row.identity.start_time = row
                .identity
                .start_time
                .saturating_add_micros(i64::try_from(index).unwrap());
            row.fields.parent_run_id = Some(missing);
            if index < 501 {
                row.fields.end_time = None;
            } else if index < 1002 {
                row.fields.metadata = Some(BTreeMap::from([(
                    orrery_core::rule::JOB_METADATA_KEY.to_owned(),
                    String::new(),
                )]));
            } else {
                expected.insert(id);
            }
            events.push(row);
        }
        f.write(events).await;
        let clock = Arc::new(ControlledClock::new(
            received.saturating_add_micros(3_000_000),
        ));
        let config = SchedulerConfig {
            page_size: 2,
            max_pages: 1,
            ..quick()
        };
        f.scheduler(config)
            .with_clock(clock.clone())
            .tick()
            .await
            .unwrap();
        assert_eq!(f.jobs(rule).await.len(), eligible.min(2));
        let restarted = f.scheduler(config).with_clock(clock);
        restarted.tick().await.unwrap();
        restarted.tick().await.unwrap();
        assert_eq!(f.evaluated(rule).await, expected);
        assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
        f.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_uses_the_whole_selected_trace_time_without_changing_run_time() {
    let f = Fixture::new().await;
    let old = Timestamp::now().saturating_add_micros(-60_000_000);
    let (orphan, mut row) = ended(f.scope, f.project, old);
    let trace = row.identity.trace_id;
    row.fields.parent_run_id = Some(RunId::new_v7());
    f.write(vec![row.clone()]).await;
    let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
    let initial = f.stored(rule).await.fresh;
    assert!(initial.received_at > old);
    let other = f
        .meta()
        .projects()
        .create(&f.scope, NewProject::named("other"))
        .await
        .unwrap()
        .id;
    let latest = Timestamp::now().saturating_add_micros(1_000_000);
    let (inner, mut descendant) = ended(f.scope, other, latest);
    descendant.identity.trace_id = trace;
    descendant.fields.parent_run_id = Some(orphan);
    descendant.fields.end_time = None;
    descendant.fields.metadata = Some(BTreeMap::from([(
        orrery_core::rule::JOB_METADATA_KEY.to_owned(),
        String::new(),
    )]));
    // A losing update-only identity's newer receive time cannot postpone the trace.
    row.identity.project_id = other;
    row.identity.start_time = row.identity.start_time.saturating_add_micros(1);
    row.received_at = latest.saturating_add_micros(600_000_000);
    row.kind = EventKind::Update;
    row.event_time = row.received_at;
    row.request_id = RequestId::new_v7();
    row.event_id = EventId::derive(row.request_id, 0);
    f.write(vec![descendant, row]).await;
    let mut query = orrery_core::query::ChangedRunsQuery::new(f.project, initial.since(), 1);
    query.until = Some(latest);
    let positioned =
        f.ch.storage
            .settled_orphans(&f.scope, &query)
            .await
            .unwrap();
    assert_eq!(positioned.len(), 1);
    assert_eq!(positioned[0].run.id, orphan);
    assert_eq!(positioned[0].run.last_received_at, Some(old));
    assert_eq!(positioned[0].position.last_received_at, latest);
    let clock = Arc::new(ControlledClock::new(
        latest.saturating_add_micros(3_000_000),
    ));
    let config = SchedulerConfig {
        page_size: 1,
        max_pages: 1,
        ..quick()
    };
    f.scheduler(config)
        .with_clock(clock.clone())
        .tick()
        .await
        .unwrap();
    assert_eq!(f.evaluated(rule).await, HashSet::from([orphan]));
    assert!(!f.evaluated(rule).await.contains(&inner));
    assert_eq!(f.stored(rule).await.fresh.received_at, latest);
    assert!(f.stored(rule).await.fresh.last.is_some());
    f.scheduler(config).with_clock(clock).tick().await.unwrap();
    assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(latest));
    assert_eq!(f.jobs(rule).await.len(), 1);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_advances_sampled_out_pages_to_a_sampled_in_tail() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 3, 0.5).await;
    let received = Timestamp::now().saturating_add_micros(1_000_000);
    let trace = TraceId::new_v7();
    let missing = RunId::new_v7();
    let mut events = Vec::new();
    let mut expected = None;
    for index in 0..5 {
        let wanted = index == 4;
        let (id, mut row) = loop {
            let candidate = ended(f.scope, f.project, received);
            if sampled(rule, candidate.0, 0.5) == wanted {
                break candidate;
            }
        };
        row.identity.trace_id = trace;
        row.identity.start_time = row.identity.start_time.saturating_add_micros(index);
        row.event_time = row.identity.start_time;
        row.fields.parent_run_id = Some(missing);
        if wanted {
            expected = Some(id);
        }
        events.push(row);
    }
    f.write(events).await;
    let clock = Arc::new(ControlledClock::new(
        received.saturating_add_micros(3_000_000),
    ));
    let config = SchedulerConfig {
        page_size: 2,
        max_pages: 1,
        ..quick()
    };
    let scheduler = f.scheduler(config).with_clock(clock.clone());
    for _ in 0..2 {
        scheduler.tick().await.unwrap();
        assert!(f.jobs(rule).await.is_empty());
        assert!(f.stored(rule).await.fresh.last.is_some());
    }
    f.scheduler(config).with_clock(clock).tick().await.unwrap();
    assert_eq!(f.evaluated(rule).await, HashSet::from([expected.unwrap()]));
    assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_keeps_one_eligible_representative_per_equal_logical_position() {
    for pending_first in [false, true] {
        let f = Fixture::new().await;
        // Separate project identities must remain independently materialized.
        let dataset = f
            .meta()
            .datasets()
            .create(
                &f.scope,
                NewDataset {
                    name: "equal-positions".to_owned(),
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
        let mut projects = Vec::new();
        for name in ["one", "two"] {
            let mut project = NewProject::named(name);
            project.experiment = Some(ExperimentDataset {
                dataset_id: dataset.id,
                version: None,
            });
            projects.push(
                f.meta()
                    .projects()
                    .create(&f.scope, project)
                    .await
                    .unwrap()
                    .id,
            );
        }
        projects.sort_unstable();
        let rule = f.rule(RuleTarget::Dataset(dataset.id), 3, 1.0).await;
        let received = Timestamp::now().saturating_add_micros(1_000_000);
        let id = RunId::new_v7();
        let mut events = Vec::new();
        for trace in [1_u128, 2] {
            let (_, mut row) = ended(
                f.scope,
                projects[usize::try_from(trace - 1).unwrap()],
                received,
            );
            row.identity.run_id = id;
            row.identity.trace_id = TraceId::from_uuid(uuid::Uuid::from_u128(trace));
            row.fields.parent_run_id = Some(RunId::new_v7());
            if trace == 1 && pending_first {
                row.fields.end_time = None;
            }
            events.push(row);
        }
        let (tail, mut row) = ended(f.scope, projects[0], received);
        row.identity.start_time = row.identity.start_time.saturating_add_micros(1);
        row.event_time = row.identity.start_time;
        row.fields.parent_run_id = Some(RunId::new_v7());
        events.push(row);
        f.write(events).await;
        let clock = Arc::new(ControlledClock::new(
            received.saturating_add_micros(3_000_000),
        ));
        let config = SchedulerConfig {
            page_size: 1,
            max_pages: 1,
            ..quick()
        };
        f.scheduler(config)
            .with_clock(clock.clone())
            .tick()
            .await
            .unwrap();
        let jobs = f.jobs(rule).await;
        assert_eq!(jobs.len(), 1);
        let expected_trace = uuid::Uuid::from_u128(if pending_first { 2 } else { 1 }).to_string();
        assert_eq!(jobs[0].payload["run"]["id"], id.to_string());
        assert_eq!(jobs[0].payload["run"]["trace_id"], expected_trace);
        let restarted = f.scheduler(config).with_clock(clock);
        restarted.tick().await.unwrap();
        restarted.tick().await.unwrap();
        assert_eq!(f.evaluated(rule).await, HashSet::from([id, tail]));
        assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
        f.drop().await;
    }
}

// A real Postgres table lock holds the enqueue boundary. Observing both
// blocked inserts proves both schedulers read the old cursor/page first.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_rolls_back_cancellation_and_losing_concurrent_cursor_commits() {
    for cancel in [true, false] {
        let f = Fixture::new().await;
        let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
        let initial = f.stored(rule).await.fresh;
        let received = Timestamp::now().saturating_add_micros(1_000_000);
        let mut events = Vec::new();
        let mut ids = Vec::new();
        for index in 1..=3_u128 {
            let (_, mut row) = ended(f.scope, f.project, received);
            let id = RunId::from_uuid(uuid::Uuid::from_u128(index));
            row.identity.run_id = id;
            row.identity.trace_id = TraceId::from_uuid(id.as_uuid());
            row.fields.parent_run_id = Some(RunId::new_v7());
            ids.push(id);
            events.push(row);
        }
        f.write(events).await;
        let clock = Arc::new(ControlledClock::new(
            received.saturating_add_micros(3_000_000),
        ));
        let config = SchedulerConfig {
            page_size: 1,
            max_pages: 1,
            ..quick()
        };
        let mut held = f.meta().pool().begin().await.unwrap();
        sqlx::query("LOCK TABLE jobs IN SHARE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        let scheduler = f.scheduler(config).with_clock(clock.clone());
        let left = tokio::spawn(async move { scheduler.tick().await });
        let right = if cancel {
            None
        } else {
            let scheduler = f.scheduler(config).with_clock(clock.clone());
            Some(tokio::spawn(async move { scheduler.tick().await }))
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() \
                   AND wait_event_type='Lock' \
                   AND query ~* 'insert[[:space:]]+into[[:space:]]+(jobs|job_groups)([[:space:](]|$)'",
            )
            .fetch_one(f.meta().pool())
            .await
            .unwrap();
            if blocked >= if cancel { 1 } else { 2 } {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "scheduler transactions did not reach the held commit boundary"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if cancel {
            left.abort();
            assert!(left.await.unwrap_err().is_cancelled());
            held.commit().await.unwrap();
            assert!(f.jobs(rule).await.is_empty());
            assert_eq!(f.stored(rule).await.fresh, initial);
        } else {
            held.commit().await.unwrap();
            let first = left.await.unwrap().unwrap();
            let second = right.unwrap().await.unwrap().unwrap();
            assert_eq!(first.jobs_enqueued + second.jobs_enqueued, 1);
            assert_eq!(f.evaluated(rule).await, HashSet::from([ids[0]]));
            let stored = f.stored(rule).await;
            assert_eq!(stored.jobs_enqueued, 1);
            assert_eq!(stored.runs_scanned, 1);
        }
        let restarted = f.scheduler(config).with_clock(clock);
        for _ in 0..4 {
            restarted.tick().await.unwrap();
        }
        assert_eq!(f.evaluated(rule).await, ids.into_iter().collect());
        assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
        f.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn orphan_paging_caps_a_combined_maximum_page_before_the_atomic_enqueue_limit() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 3, 1.0).await;
    let received = Timestamp::now().saturating_add_micros(1_000_000);
    let trace = TraceId::new_v7();
    let missing = RunId::new_v7();
    let limit = orrery_queue::MAX_ENQUEUE;
    let mut events = Vec::new();
    let mut ids = Vec::new();
    let mut starts = Vec::new();
    for index in 0..limit + 2 {
        let (id, mut row) = ended(f.scope, f.project, received);
        row.identity.start_time =
            received.saturating_add_micros(-2_000_000 + i64::try_from(index).unwrap());
        row.event_time = row.identity.start_time;
        if index % 2 == 1 {
            row.identity.trace_id = trace;
            row.fields.parent_run_id = Some(missing);
        }
        ids.push(id);
        starts.push(row.identity.start_time);
        events.push(row);
    }
    f.write(events).await;
    let clock = Arc::new(ControlledClock::new(
        received.saturating_add_micros(3_000_000),
    ));
    let config = SchedulerConfig {
        page_size: orrery_core::query::MAX_CHANGED_RUNS,
        max_pages: 1,
        ..quick()
    };
    let first = f
        .scheduler(config)
        .with_clock(clock.clone())
        .tick()
        .await
        .unwrap();
    assert_eq!(
        first.failed, 0,
        "combined streams must respect the existing atomic enqueue limit"
    );
    assert_eq!(
        f.evaluated(rule).await,
        ids[..limit].iter().copied().collect()
    );
    assert_eq!(
        f.stored(rule).await.fresh,
        RuleCursor {
            received_at: received,
            last: Some((starts[limit - 1], ids[limit - 1])),
        }
    );
    let restarted = f.scheduler(config).with_clock(clock);
    restarted.tick().await.unwrap();
    assert_eq!(f.evaluated(rule).await, ids.iter().copied().collect());
    assert_eq!(f.stored(rule).await.fresh, RuleCursor::at(received));
    restarted.tick().await.unwrap();
    assert_eq!(f.jobs(rule).await.len(), limit + 2);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_sparse_end_is_scheduled_after_the_cursor_passes_its_parented_start() {
    let f = Fixture::new().await;
    let rule = f.rule(RuleTarget::Project(f.project), 1, 1.0).await;
    f.ch.set_aggregate_merges(false).await;
    let old = Timestamp::now().saturating_add_micros(1_000_000);
    let latest = old.saturating_add_micros(10_000_000);
    let id = RunId::new_v7();
    let start = old.saturating_add_micros(-1_000_000);
    f.write(vec![event(
        f.scope,
        f.project,
        id,
        start,
        EventKind::Start,
        old,
        RunFields {
            parent_run_id: Some(RunId::new_v7()),
            ..RunFields::default()
        },
    )])
    .await;
    let clock = Arc::new(ControlledClock::new(old.saturating_add_micros(3_000_000)));
    f.scheduler(quick())
        .with_clock(clock.clone())
        .tick()
        .await
        .unwrap();
    assert!(f.jobs(rule).await.is_empty(), "the child has not ended");
    assert_eq!(f.stored(rule).await.settle, RuleCursor::at(old));
    f.write(vec![event(
        f.scope,
        f.project,
        id,
        start,
        EventKind::End,
        latest,
        RunFields {
            end_time: Some(latest),
            ..RunFields::default()
        },
    )])
    .await;
    clock.set(latest.saturating_add_micros(3_000_000));
    let restarted = f.scheduler(quick()).with_clock(clock.clone());
    restarted.tick().await.unwrap();
    assert_eq!(f.stored(rule).await.settle, RuleCursor::at(latest));
    assert_eq!(f.evaluated(rule).await, HashSet::from([id]));
    clock.set(latest.saturating_add_micros(4_000_000));
    f.scheduler(quick()).with_clock(clock).tick().await.unwrap();
    assert_eq!(
        f.jobs(rule).await.len(),
        1,
        "no loss or duplicate after restart"
    );
    f.ch.set_aggregate_merges(true).await;
    f.drop().await;
}
