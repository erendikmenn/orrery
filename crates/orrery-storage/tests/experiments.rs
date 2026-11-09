//! Experiment aggregates and comparisons against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod common;

use common::{TestDb, at, event, scope};
use orrery_core::experiment::{ComparisonQuery, ExperimentsQuery};
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::ids::{ExampleId, FeedbackId, ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::query::TimeRange;
use orrery_core::run::{EventKind, Payload, RunEvent, RunFields, RunIdentity, RunStatus, RunType};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{Storage, WriteBatch};
use serde_json::json;
use uuid::Uuid;

/// A root run of `project` for `example`: started at `start`, ended after
/// `millis` with `outputs` or `error` (open without `millis`), and an LLM
/// child with `tokens` tokens costing `tokens` micro-dollars.
struct Root<'a> {
    project: ProjectId,
    example: Option<ExampleId>,
    start: Timestamp,
    millis: Option<i64>,
    outputs: &'a str,
    error: Option<&'a str>,
    tokens: u64,
}

fn identity(
    scope: WorkspaceScope,
    project: ProjectId,
    trace: TraceId,
    run: RunId,
    start: Timestamp,
) -> RunIdentity {
    RunIdentity {
        workspace_id: scope.workspace_id(),
        project_id: project,
        trace_id: trace,
        run_id: run,
        start_time: start,
    }
}

/// The events of a root (create and end in one event, as batched SDK
/// runs are) and its child; returns the root's (trace, run).
fn root_events(
    scope: WorkspaceScope,
    root: &Root<'_>,
    events: &mut Vec<RunEvent>,
) -> (TraceId, RunId) {
    let end = root
        .millis
        .map(|ms| root.start.saturating_add_micros(ms * 1_000));
    root_events_ending(scope, root, end, events)
}

/// As [`root_events`], ending at `end` to the microsecond.
fn root_events_ending(
    scope: WorkspaceScope,
    root: &Root<'_>,
    end: Option<Timestamp>,
    events: &mut Vec<RunEvent>,
) -> (TraceId, RunId) {
    let uuid = Uuid::now_v7();
    let (trace, run) = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
    let fields = RunFields {
        name: Some("target".to_owned()),
        run_type: Some(RunType::chain()),
        reference_example_id: root.example,
        end_time: end,
        outputs: end.map(|_| Payload::inline(root.outputs.to_owned())),
        error: root.error.map(|e| Payload::inline(format!("\"{e}\""))),
        ..RunFields::default()
    };
    let identity_of = |run, start| identity(scope, root.project, trace, run, start);
    events.push(event(
        identity_of(run, root.start),
        EventKind::Start,
        1,
        at(1),
        fields,
    ));
    let child = RunId::new_v7();
    let child_start = root.start.saturating_add_micros(10);
    let child_fields = RunFields {
        name: Some("llm".to_owned()),
        run_type: Some(RunType::new(RunType::LLM)),
        parent_run_id: Some(run),
        end_time: Some(child_start.saturating_add_micros(1_000)),
        tokens: TokenUsage {
            prompt_tokens: Some(root.tokens / 2),
            completion_tokens: Some(root.tokens - root.tokens / 2),
            total_tokens: Some(root.tokens),
        },
        cost: CostUsage {
            prompt_cost: None,
            completion_cost: None,
            total_cost: Some(Usd::from_nanos(i64::try_from(root.tokens).unwrap() * 1_000)),
        },
        ..RunFields::default()
    };
    events.push(event(
        identity_of(child, child_start),
        EventKind::Start,
        2,
        at(1),
        child_fields,
    ));
    (trace, run)
}

fn on_run(run: RunId, trace: TraceId, key: &str, score: f64) -> NewFeedback {
    let mut new = NewFeedback::new(FeedbackId::new_v7(), key);
    new.run_id = Some(run);
    new.trace_id = Some(trace);
    new.score = Some(Score::Number(score));
    new
}

fn range() -> TimeRange {
    TimeRange {
        from: at(-86_400),
        to: at(86_400),
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiments_are_aggregated_and_compared_per_example() {
    let db = TestDb::new().await;
    let scope = scope();
    let (first, second, tracing) = (
        ProjectId::new_v7(),
        ProjectId::new_v7(),
        ProjectId::new_v7(),
    );
    // Byte order puts `a` before `b`; ClickHouse's own UUID order (by
    // the low half first) would not.
    let a = ExampleId::from_uuid("00000000-0000-0000-ffff-000000000000".parse().unwrap());
    let b = ExampleId::from_uuid("00000000-0000-0001-0000-000000000000".parse().unwrap());
    let c = ExampleId::from_uuid("00000000-0000-0002-0000-000000000000".parse().unwrap());

    let mut events = Vec::new();
    let root = |project, example, offset: i64, millis, error, tokens| Root {
        project,
        example: Some(example),
        start: at(offset),
        millis,
        outputs: r#"{"answer":"yes"}"#,
        error,
        tokens,
    };
    // The first experiment: two repetitions of a, b and c (b's second
    // failed), and a root without an example.
    let mut firsts = Vec::new();
    for (i, (example, error)) in [
        (a, None),
        (a, None),
        (b, None),
        (b, Some("boom")),
        (c, None),
        (c, None),
    ]
    .into_iter()
    .enumerate()
    {
        let i = i64::try_from(i).unwrap();
        firsts.push(root_events(
            scope,
            &root(first, example, i * 10, Some(100 * (i + 1)), error, 10),
            &mut events,
        ));
    }
    root_events(
        scope,
        &Root {
            example: None,
            ..root(first, a, 100, Some(5), None, 1)
        },
        &mut events,
    );
    // The second experiment: a once, and c still running; nothing for b.
    let second_a = root_events(scope, &root(second, a, 3, Some(40), None, 20), &mut events);
    root_events(scope, &root(second, c, 4, None, None, 0), &mut events);
    // A tracing project's root with an example is not compared.
    root_events(scope, &root(tracing, a, 5, Some(1), None, 1), &mut events);
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();

    // Feedback: on the first experiment's roots (two keys on one), on a
    // child (not counted), and summary feedback on the experiment.
    let (trace, run) = firsts[0];
    let mut judged = on_run(run, trace, "correct", 1.0);
    judged.source_run_id = Some(RunId::new_v7());
    judged.comment = Some("right".to_owned());
    judged.value = Some(json!("yes"));
    let mut entries = vec![
        judged.clone(),
        on_run(run, trace, "concise", 0.5),
        on_run(firsts[1].1, firsts[1].0, "correct", 0.0),
        on_run(second_a.1, second_a.0, "correct", 1.0),
    ];
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "accuracy");
    summary.project_id = Some(first);
    summary.score = Some(Score::Number(0.75));
    entries.push(summary);
    db.storage.create_feedback(&scope, entries).await.unwrap();

    let query = ExperimentsQuery {
        project_ids: vec![first, second, tracing],
        range: range(),
        feedback_keys: None,
    };
    let aggregates = db
        .storage
        .experiment_aggregates(&scope, &query)
        .await
        .unwrap();
    let one = &aggregates[&first];
    assert_eq!(one.runs.run_count, 6);
    assert_eq!(one.runs.error_count, 1);
    assert_eq!(one.runs.example_count, 3);
    assert_eq!(one.runs.open_roots, 0);
    // Latencies 100..600 ms: the median interpolates to 350.
    assert_eq!(one.runs.latency_p50_ms, Some(350.0));
    assert!(one.runs.latency_p99_ms.unwrap() > 590.0);
    // Seven LLM children: six of 10 tokens and one of 1.
    assert_eq!(one.runs.tokens.total_tokens, Some(61));
    assert_eq!(one.runs.total_cost, Some(Usd::from_nanos(61_000)));
    assert_eq!(one.runs.last_activity, Some(at(1)));
    assert_eq!(
        one.runs.last_root_end,
        Some(at(100).saturating_add_micros(5_000))
    );
    assert_eq!(one.feedback.runs["correct"].n, 2);
    assert_eq!(one.feedback.runs["correct"].avg, Some(0.5));
    assert_eq!(one.feedback.runs["concise"].n, 1);
    assert_eq!(one.feedback.project["accuracy"].avg, Some(0.75));
    let two = &aggregates[&second];
    assert_eq!((two.runs.run_count, two.runs.open_roots), (2, 1));
    assert_eq!(two.runs.example_count, 2);
    assert_eq!(two.runs.latency_p50_ms, Some(40.0));
    assert_eq!(two.feedback.runs["correct"].n, 1);
    assert!(two.feedback.project.is_empty());
    // Restricted to some keys.
    let only_correct = ExperimentsQuery {
        feedback_keys: Some(vec!["correct".to_owned()]),
        ..query.clone()
    };
    let restricted = db
        .storage
        .experiment_aggregates(&scope, &only_correct)
        .await
        .unwrap();
    let keys: Vec<&String> = restricted[&first].feedback.runs.keys().collect();
    assert_eq!(keys, ["correct"]);
    assert!(restricted[&first].feedback.project.is_empty());

    // Comparison pages, by example id in byte order.
    let compare = |cursor: Option<String>| ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: vec![first, second],
            range: range(),
            feedback_keys: None,
        },
        cursor,
        limit: 2,
    };
    let page = db
        .storage
        .compare_experiments(&scope, &compare(None))
        .await
        .unwrap();
    let examples: Vec<ExampleId> = page.rows.iter().map(|r| r.example_id).collect();
    assert_eq!(examples, [a, b]);
    let row_a = &page.rows[0];
    let projects: Vec<ProjectId> = row_a.runs.iter().map(|r| r.project_id).collect();
    let mut expected = vec![first, first, second];
    if first > second {
        expected = vec![second, first, first];
    }
    assert_eq!(projects, expected);
    let earliest = row_a.runs.iter().find(|r| r.run_id == firsts[0].1).unwrap();
    assert_eq!(earliest.status, RunStatus::Success);
    assert_eq!(
        earliest.outputs_preview.as_deref(),
        Some(r#"{"answer":"yes"}"#)
    );
    assert_eq!(earliest.latency_ms, Some(100.0));
    // The trace's totals: its LLM child.
    assert_eq!(earliest.tokens.total_tokens, Some(10));
    assert_eq!(earliest.cost.total_cost, Some(Usd::from_nanos(10_000)));
    let correct = &earliest.feedback["correct"];
    assert_eq!(correct.len(), 1);
    assert_eq!(correct[0].id, judged.id);
    assert_eq!(correct[0].score, Some(Score::Number(1.0)));
    assert_eq!(correct[0].value, Some(json!("yes")));
    assert_eq!(correct[0].comment.as_deref(), Some("right"));
    assert_eq!(correct[0].source_run_id, judged.source_run_id);
    assert_eq!(earliest.feedback["concise"].len(), 1);
    // Repetitions are earliest first.
    let first_runs: Vec<RunId> = row_a
        .runs
        .iter()
        .filter(|r| r.project_id == first)
        .map(|r| r.run_id)
        .collect();
    assert_eq!(first_runs, [firsts[0].1, firsts[1].1]);
    // b: only the first experiment, one failure.
    let row_b = &page.rows[1];
    assert!(row_b.runs.iter().all(|r| r.project_id == first));
    let statuses: Vec<RunStatus> = row_b.runs.iter().map(|r| r.status).collect();
    assert_eq!(statuses, [RunStatus::Success, RunStatus::Error]);
    assert_eq!(row_b.runs[1].error_preview.as_deref(), Some("\"boom\""));
    let next = page.next_cursor.clone().expect("a next page");
    let last = db
        .storage
        .compare_experiments(&scope, &compare(Some(next)))
        .await
        .unwrap();
    assert_eq!(last.next_cursor, None);
    assert_eq!(last.rows.len(), 1);
    assert_eq!(last.rows[0].example_id, c);
    let open = last.rows[0]
        .runs
        .iter()
        .find(|r| r.project_id == second)
        .unwrap();
    assert_eq!(open.status, RunStatus::Pending);
    assert_eq!(open.outputs_preview, None);
    // Restricted to some keys.
    let only = ComparisonQuery {
        experiments: ExperimentsQuery {
            feedback_keys: Some(vec!["concise".to_owned()]),
            ..compare(None).experiments
        },
        ..compare(None)
    };
    let page = db.storage.compare_experiments(&scope, &only).await.unwrap();
    let keys: Vec<&String> = page.rows[0]
        .runs
        .iter()
        .flat_map(|r| r.feedback.keys())
        .collect();
    assert_eq!(keys, ["concise"]);

    // Grouping in key order (larger reads) gives the same answers as
    // FINAL.
    let mut config = common::config(&db.name);
    config.reads.final_merge_rows = 0;
    let grouped = orrery_storage::ClickHouseStorage::new(config).unwrap();
    assert_eq!(
        grouped.experiment_aggregates(&scope, &query).await.unwrap(),
        aggregates
    );
    for cursor in [
        None,
        db.storage
            .compare_experiments(&scope, &compare(None))
            .await
            .unwrap()
            .next_cursor,
    ] {
        assert_eq!(
            grouped
                .compare_experiments(&scope, &compare(cursor.clone()))
                .await
                .unwrap(),
            db.storage
                .compare_experiments(&scope, &compare(cursor))
                .await
                .unwrap()
        );
    }
    grouped.shutdown().await;

    // Another workspace sees nothing; a bad cursor is refused.
    let other = common::scope();
    let foreign = db
        .storage
        .experiment_aggregates(&other, &query)
        .await
        .unwrap();
    assert_eq!(foreign[&first].runs.run_count, 0);
    assert!(foreign[&first].feedback.runs.is_empty());
    let page = db
        .storage
        .compare_experiments(&other, &compare(None))
        .await
        .unwrap();
    assert!(page.rows.is_empty());
    assert_eq!(page.next_cursor, None);
    assert!(
        db.storage
            .compare_experiments(&scope, &compare(Some("runs1.e30".to_owned())))
            .await
            .is_err()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn comparison_previews_count_unicode_scalars() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let example = ExampleId::new_v7();
    let text = "😀a\u{301}👩\u{200d}💻".repeat(1000);
    let outputs = json!({"text": text}).to_string();
    let error = serde_json::to_string(&text).unwrap();
    let mut events = Vec::new();
    root_events(
        scope,
        &Root {
            project,
            example: Some(example),
            start: at(0),
            millis: Some(5),
            outputs: &outputs,
            error: Some(&text),
            tokens: 0,
        },
        &mut events,
    );
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: vec![project],
            range: range(),
            feedback_keys: None,
        },
        cursor: None,
        limit: 2,
    };
    let result = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    let run = &result.rows[0].runs[0];
    assert_eq!(
        run.outputs_preview,
        Some(outputs.chars().take(2048).collect())
    );
    assert_eq!(run.error_preview, Some(error.chars().take(2048).collect()));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just security limits"]
async fn lim036_comparison_run_page_and_per_example_boundaries() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let examples: Vec<_> = (1..=21)
        .map(|i| ExampleId::from_uuid(Uuid::from_u128(i)))
        .collect();
    let query = ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: vec![project],
            range: range(),
            feedback_keys: None,
        },
        cursor: None,
        limit: 200,
    };
    let mut events = vec![];
    for example in &examples[..20] {
        for i in 0..100 {
            root_events(
                scope,
                &Root {
                    project,
                    example: Some(*example),
                    start: at(i),
                    millis: Some(1),
                    outputs: "{}",
                    error: None,
                    tokens: 0,
                },
                &mut events,
            );
        }
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let at_limit = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    assert_eq!(at_limit.rows.len(), 20);
    assert_eq!(
        at_limit
            .rows
            .iter()
            .map(|row| row.runs.len())
            .sum::<usize>(),
        2000
    );
    assert!(at_limit.next_cursor.is_none());
    let mut extra = vec![];
    // The 101st repetition cannot displace the first 100; the 2,001st
    // eligible run must move to the next comparison page.
    for example in [examples[0], examples[20]] {
        root_events(
            scope,
            &Root {
                project,
                example: Some(example),
                start: at(101),
                millis: Some(1),
                outputs: "{}",
                error: None,
                tokens: 0,
            },
            &mut extra,
        );
    }
    db.storage
        .write(WriteBatch::of_events(scope, extra))
        .await
        .unwrap();
    let over = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    assert_eq!(over.rows, at_limit.rows);
    assert!(over.next_cursor.is_some());
    let next = db
        .storage
        .compare_experiments(
            &scope,
            &ComparisonQuery {
                cursor: over.next_cursor,
                ..query
            },
        )
        .await
        .unwrap();
    assert_eq!(next.rows.len(), 1);
    assert_eq!(next.rows[0].runs.len(), 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just security limits"]
async fn lim036_feedback_key_run_and_preview_boundaries() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let mut events = vec![];
    let (trace, run) = root_events(
        scope,
        &Root {
            project,
            example: Some(ExampleId::new_v7()),
            start: at(0),
            millis: Some(1),
            outputs: "{}",
            error: None,
            tokens: 0,
        },
        &mut events,
    );
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: vec![project],
            range: range(),
            feedback_keys: None,
        },
        cursor: None,
        limit: 200,
    };
    let entries = ["a", "b"]
        .into_iter()
        .flat_map(|key| {
            (0..50).map(move |_| {
                let mut entry = on_run(run, trace, key, 1.0);
                entry.comment = Some("ü".repeat(500));
                entry.value = Some(json!("a".repeat(498))); // 500 JSON bytes including quotes.
                entry
            })
        })
        .collect();
    db.storage.create_feedback(&scope, entries).await.unwrap();
    let at_limit = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    let feedback = &at_limit.rows[0].runs[0].feedback;
    assert_eq!(feedback["a"].len(), 50);
    assert_eq!(feedback["b"].len(), 50);
    assert!(feedback.values().flatten().all(|entry| !entry.truncated
        && entry.comment.as_ref().unwrap().chars().count() == 500
        && entry.value.as_ref().unwrap().to_string().len() == 500));
    let mut over = on_run(run, trace, "a", 1.0);
    over.comment = Some("ü".repeat(501));
    over.value = Some(json!("a".repeat(499)));
    let id = over.id;
    db.storage
        .create_feedback(&scope, vec![over, on_run(run, trace, "c", 1.0)])
        .await
        .unwrap();
    let page = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    let feedback = &page.rows[0].runs[0].feedback;
    assert_eq!(feedback.values().map(Vec::len).sum::<usize>(), 100);
    assert_eq!(feedback["a"].len(), 50);
    assert!(!feedback.contains_key("c"));
    let preview = feedback["a"].iter().find(|entry| entry.id == id).unwrap();
    assert!(preview.truncated);
    assert!(preview.value.is_none());
    assert_eq!(preview.comment.as_ref().unwrap().chars().count(), 500);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just security limits"]
async fn lim036_feedback_page_10000_and_10001() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let mut events = vec![];
    let mut feedback = vec![];
    let mut last = None;
    for i in 1..=101 {
        let (trace, run) = root_events(
            scope,
            &Root {
                project,
                example: Some(ExampleId::from_uuid(Uuid::from_u128(i))),
                start: at(0),
                millis: Some(1),
                outputs: "{}",
                error: None,
                tokens: 0,
            },
            &mut events,
        );
        if i <= 100 {
            for key in ["a", "b"] {
                for _ in 0..50 {
                    feedback.push(on_run(run, trace, key, 1.0));
                }
            }
        }
        last = Some((trace, run));
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    for part in feedback.chunks(1000) {
        db.storage
            .create_feedback(&scope, part.to_vec())
            .await
            .unwrap();
    }
    let query = ComparisonQuery {
        experiments: ExperimentsQuery {
            project_ids: vec![project],
            range: range(),
            feedback_keys: None,
        },
        cursor: None,
        limit: 200,
    };
    let at_limit = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    assert_eq!(at_limit.rows.len(), 101);
    assert!(at_limit.next_cursor.is_none());
    let entries = |page: &orrery_core::experiment::ComparisonPage| {
        page.rows
            .iter()
            .flat_map(|row| &row.runs)
            .flat_map(|run| run.feedback.values())
            .map(Vec::len)
            .sum::<usize>()
    };
    assert_eq!(entries(&at_limit), 10000);
    let (trace, run) = last.unwrap();
    db.storage
        .create_feedback(&scope, vec![on_run(run, trace, "a", 1.0)])
        .await
        .unwrap();
    let over = db
        .storage
        .compare_experiments(&scope, &query)
        .await
        .unwrap();
    assert_eq!(over.rows.len(), 100);
    assert_eq!(entries(&over), 10000);
    assert!(over.next_cursor.is_some());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiment_p50_is_rounded_to_a_microsecond() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let mut events = Vec::new();
    // 100 and 104 microseconds: ClickHouse interpolates 0.10200000000000001 ms
    // in binary64, and the exact median 102 us is 0.102 ms.
    for (i, micros) in [100, 104].into_iter().enumerate() {
        let start = at(i64::try_from(i).unwrap() * 10);
        let root = Root {
            project,
            example: Some(ExampleId::new_v7()),
            start,
            millis: None,
            outputs: r#"{"answer":"yes"}"#,
            error: None,
            tokens: 1,
        };
        let end = Some(start.saturating_add_micros(micros));
        root_events_ending(scope, &root, end, &mut events);
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = ExperimentsQuery {
        project_ids: vec![project],
        range: range(),
        feedback_keys: None,
    };
    let aggregates = db
        .storage
        .experiment_aggregates(&scope, &query)
        .await
        .unwrap();
    let stats = &aggregates[&project].runs;
    assert_eq!(stats.latency_p50_ms, Some(0.102));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiment_latency_quantiles_are_exact_r7_rounded_to_a_microsecond() {
    let db = TestDb::new().await;
    let scope = scope();
    let project = ProjectId::new_v7();
    let mut events = Vec::new();
    for (i, millis) in [100, 100, 100, 600_100].into_iter().enumerate() {
        let root = Root {
            project,
            example: Some(ExampleId::new_v7()),
            start: at(i64::try_from(i).unwrap() * 10),
            millis: Some(millis),
            outputs: r#"{"answer":"yes"}"#,
            error: None,
            tokens: 1,
        };
        root_events(scope, &root, &mut events);
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = ExperimentsQuery {
        project_ids: vec![project],
        range: range(),
        feedback_keys: None,
    };
    let aggregates = db
        .storage
        .experiment_aggregates(&scope, &query)
        .await
        .unwrap();
    let stats = &aggregates[&project].runs;
    assert_eq!(stats.latency_p50_ms, Some(100.0));
    assert_eq!(stats.latency_p99_ms, Some(582_100.0));
    db.drop().await;
}
