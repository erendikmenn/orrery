//! Deleting traces end to end against real ClickHouse and Postgres and a
//! blob store (`docs/contracts/data-model.md` section 4.4, ADR 0034): the
//! admin gate, the tombstone written before the answer, the fence, and
//! the physical removal of rows, blobs and cascades.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_api::deletion::{DeletionConfig, DeletionStores, run_due};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::job::{JobGrants, JobKind};
use orrery_core::time::Timestamp;
use orrery_meta::ApiKeyRole;
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use orrery_storage::Storage as _;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use support::{Fixture, ago, ended, request, root_run, send};

const LARGE_OUTPUT_BYTES: usize = 70 * 1024;

async fn admin(f: &Fixture) -> String {
    f.pg.meta
        .api_keys()
        .create_with_role(&f.scope, "ops", None, ApiKeyRole::Admin)
        .await
        .unwrap()
        .key
        .expose()
        .clone()
}

fn stores(f: &Fixture) -> DeletionStores {
    DeletionStores {
        storage: Arc::new(f.ch.storage.clone()),
        meta: f.pg.meta.clone(),
        blob: f.blob.clone(),
        queue: JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default()),
    }
}

/// Makes the settle delay already passed, and runs what is due.
async fn run_passes(f: &Fixture) -> usize {
    sqlx::query("UPDATE trace_deletions SET next_pass_at = now() - interval '1 hour' WHERE status = 'pending'")
        .execute(f.pg.meta.pool())
        .await
        .unwrap();
    run_due(
        &stores(f),
        DeletionConfig {
            repeat_after: Duration::from_secs(3_600),
            claim: Duration::from_secs(60),
        },
    )
    .await
}

fn traced(name: &str) -> (RunId, Value) {
    let run = RunId::new_v7();
    let output = json!({"answer": "y".repeat(LARGE_OUTPUT_BYTES)});
    (
        run,
        ended(
            root_run(run, ago(30), "app", name, "chain"),
            10,
            &output,
            None,
        ),
    )
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn only_admins_delete_traces_and_the_tombstone_comes_first() {
    let f = Fixture::new().await;
    let router = f.router();
    let (run, post) = traced("doomed");
    f.ingest_batch(&router, &json!({"post": [post]})).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id
            .to_string();
    let trace = run.to_string();
    let body = json!({"project_id": project, "trace_ids": [trace]});

    // A member key is refused, and the trace stays unfenced.
    let refused = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&f.key),
            Some(&body),
        ),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let trace_id = TraceId::from_uuid(run.as_uuid());
    assert!(
        !f.pg
            .meta
            .trace_deletions()
            .is_fenced(&f.scope, trace_id)
            .await
            .unwrap()
    );

    // An unknown project is 404, for an admin too.
    let admin_key = admin(&f).await;
    let unknown = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": TraceId::new_v7().to_string(), "trace_ids": [trace]})),
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);

    // An admin key gets 202 and a deletion id, with the fence and the
    // tombstone durable before the answer.
    let accepted = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&body),
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    assert!(
        f.pg.meta
            .trace_deletions()
            .is_fenced(&f.scope, trace_id)
            .await
            .unwrap()
    );
    let tombstones = f
        .blob
        .list_tombstones(f.scope.workspace_id())
        .await
        .unwrap();
    assert_eq!(tombstones.len(), 1);
    assert_eq!(tombstones[0].trace_ids, vec![trace_id]);
    let id = accepted.body["id"].as_str().unwrap();
    let status = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/trace-deletions/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(status.body["status"], "pending");
    assert_eq!(status.body["trace_count"], 1);

    // A late span of the deleted trace is dropped by the same process.
    let late = RunId::new_v7();
    let mut late_post = root_run(late, ago(20), "app", "late", "chain");
    late_post["trace_id"] = json!(trace);
    let dotted = format!(
        "{}.{}",
        orrery_ingest::testing::dotted_order(None, ago(30), run),
        orrery_core::dotted_order::segment_text(ago(20), late)
    );
    late_post["dotted_order"] = json!(dotted);
    late_post["parent_run_id"] = json!(trace);
    f.ingest_batch(&router, &json!({"post": [late_post]})).await;
    assert!(
        f.ch.storage
            .get_run(&f.scope, late, None)
            .await
            .unwrap()
            .is_none()
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn langsmith_deletes_ignore_runs_of_other_projects_and_fence_unknown_ids() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("in-app");
    let (other, other_post) = traced("in-other");
    let mut other_post = other_post;
    other_post["session_name"] = json!("other");
    f.ingest_batch(&router, &json!({"post": [post, other_post]}))
        .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id
            .to_string();
    let unknown = TraceId::new_v7();
    let answer = send(
        &router,
        request(
            Method::POST,
            "/langsmith/runs/delete",
            Some(&admin_key),
            Some(&json!({"session_id": project, "trace_ids": [run.to_string(), other.to_string(), unknown.to_string()]})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body, json!({}));
    let fenced =
        f.pg.meta
            .trace_deletions()
            .fenced_among(
                &f.scope,
                &[
                    TraceId::from_uuid(run.as_uuid()),
                    TraceId::from_uuid(other.as_uuid()),
                    unknown,
                ],
            )
            .await
            .unwrap();
    assert!(fenced.contains(&TraceId::from_uuid(run.as_uuid())));
    assert!(!fenced.contains(&TraceId::from_uuid(other.as_uuid())));
    assert!(fenced.contains(&unknown), "a late span cannot create it");

    // A member key and unknown fields are refused the LangSmith way.
    for (key, body, status) in [
        (
            f.key.as_str(),
            json!({"session_id": project, "trace_ids": [unknown.to_string()]}),
            StatusCode::FORBIDDEN,
        ),
        (
            admin_key.as_str(),
            json!({"session_id": project, "trace_ids": [unknown.to_string()], "metadata": {}}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let answer = send(
            &router,
            request(
                Method::POST,
                "/langsmith/runs/delete",
                Some(key),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(answer.status, status, "{}", answer.body);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_only_feedback_after_the_delete_is_refused_for_every_run_of_the_trace() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let root = RunId::new_v7();
    let start = ago(30);
    let order = orrery_ingest::testing::dotted_order(None, start, root);
    let child = RunId::new_v7();
    let child_post = support::child_run(
        &support::Child {
            id: child,
            trace: root,
            parent: root,
            parent_order: &order,
            start: ago(29),
        },
        "app",
        "child",
        "llm",
    );
    f.ingest_batch(
        &router,
        &json!({"post": [root_run(root, start, "app", "agent", "chain"), child_post]}),
    )
    .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [root.to_string()]})),
        ),
    )
    .await;
    assert_eq!(run_passes(&f).await, 1);

    for (run, comment) in [(root, "late-root"), (child, "late-child")] {
        let late = send(
            &router,
            request(
                Method::POST,
                "/langsmith/feedback",
                Some(&f.key),
                Some(&json!({"run_id": run.to_string(), "key": "score", "comment": comment})),
            ),
        )
        .await;
        assert_eq!(
            late.status,
            StatusCode::NOT_FOUND,
            "{comment}: {}",
            late.body
        );
        let listed = send(
            &router,
            request(
                Method::GET,
                &format!("/api/v1/feedback?run_id={run}"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(listed.body["items"], json!([]), "{}", listed.body);
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_source_run_set_by_a_client_does_not_cascade() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (doomed, doomed_post) = traced("doomed");
    let (victim, victim_post) = traced("victim");
    let (judge, judge_post) = traced("judge");
    f.ingest_batch(
        &router,
        &json!({"post": [doomed_post, victim_post, judge_post]}),
    )
    .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;

    // A real judge trace, from a job whose row is compacted away.
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "src:judge");
    job.grants.trace = Some(orrery_core::job::TraceGrant {
        trace_id: TraceId::from_uuid(judge.as_uuid()),
        project: orrery_core::job::ProjectGrant::Name("evaluators".to_owned()),
        reference_example_id: None,
    });
    JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default())
        .enqueue(&f.scope, &[job])
        .await
        .unwrap();
    sqlx::query("DELETE FROM jobs")
        .execute(f.pg.meta.pool())
        .await
        .unwrap();

    // A member key names an unrelated trace as a source run; the job's
    // trace is named too.
    for (source, key) in [(victim, "score"), (judge, "judged")] {
        let feedback = send(
            &router,
            request(
                Method::POST,
                "/api/v1/feedback",
                Some(&f.key),
                Some(&json!({"run_id": doomed.to_string(), "key": key, "score": 1, "source_run_id": source.to_string()})),
            ),
        )
        .await;
        assert_eq!(feedback.status, StatusCode::CREATED, "{}", feedback.body);
    }
    send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [doomed.to_string()]})),
        ),
    )
    .await;
    assert_eq!(run_passes(&f).await, 1);

    let meta = f.pg.meta.trace_deletions();
    assert!(
        f.ch.storage
            .get_run(&f.scope, victim, None)
            .await
            .unwrap()
            .is_some(),
        "the unrelated trace stays"
    );
    assert!(
        !meta
            .is_fenced(&f.scope, TraceId::from_uuid(victim.as_uuid()))
            .await
            .unwrap(),
        "and is not fenced"
    );
    assert!(
        f.ch.storage
            .get_run(&f.scope, judge, None)
            .await
            .unwrap()
            .is_none(),
        "a real job's trace still goes, however old the job"
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_follow_up_tombstone_lists_runs_feedback_and_every_feedback_hour() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("gone");
    f.ingest_batch(&router, &json!({"post": [post]})).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    let trace = TraceId::from_uuid(run.as_uuid());

    // Feedback stamped five days ago, in an hour with no event of the trace.
    let old = ago(5 * 24 * 3600);
    let mut feedback =
        orrery_core::feedback::NewFeedback::new(orrery_core::ids::FeedbackId::new_v7(), "score");
    feedback.run_id = Some(run);
    feedback.trace_id = Some(trace);
    feedback.written = Some(orrery_core::feedback::FeedbackStamp {
        at: old,
        version: 7,
    });
    let rows =
        f.ch.storage
            .prepare_feedback(&f.scope, vec![feedback])
            .await
            .unwrap();
    let id = rows[0].id;
    let mut batch = orrery_storage::WriteBatch::new(f.scope);
    batch.feedback = rows
        .into_iter()
        .map(|feedback| orrery_storage::FeedbackWrite {
            feedback,
            deleted: false,
        })
        .collect();
    batch.urgent = true;
    f.ch.storage.write(batch).await.unwrap();

    send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(run_passes(&f).await, 1);
    let tombstones = f
        .blob
        .list_tombstones(f.scope.workspace_id())
        .await
        .unwrap();
    let follow_up = tombstones
        .iter()
        .find(|t| !t.run_ids.is_empty())
        .expect("the first pass writes the follow-up tombstone");
    assert_eq!(follow_up.run_ids, vec![run]);
    assert_eq!(follow_up.feedback_ids, vec![id]);
    let hour = old.as_micros().div_euclid(3_600_000_000);
    assert!(follow_up.hours.contains(&hour), "{:?}", follow_up.hours);
    assert!(
        follow_up.hours.iter().any(|h| *h != hour),
        "the trace's own hours are listed too: {:?}",
        follow_up.hours
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_traces_of_a_deleted_project_can_still_be_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("gone");
    f.ingest_batch(&router, &json!({"post": [post]})).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    let deleted = send(
        &router,
        request(
            Method::DELETE,
            &format!("/api/v1/projects/{project}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);

    let accepted = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    assert_eq!(run_passes(&f).await, 1);
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );

    // An id that was never a project still is not one.
    let unknown = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": TraceId::new_v7().to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_delete_removes_every_fresh_replay_copy_of_a_payload() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("gone");
    f.ingest_batch(&router, &json!({"post": [post]})).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    let live =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap()
            .outputs
            .and_then(|p| p.pointer)
            .expect("the outputs are offloaded");
    // Two fresh replays each wrote a copy; after a cutover the rows would
    // name one of them, either way all of them go.
    let copies: Vec<_> = (0..2)
        .map(|_| {
            let path =
                f.blob_dir()
                    .join(format!("replays/{}/{}", uuid::Uuid::now_v7(), live.key()));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"copy").unwrap();
            path
        })
        .collect();

    send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(run_passes(&f).await, 1);
    assert!(f.blob.fetch_payload(&f.scope, &live).await.is_err());
    for path in copies {
        assert!(!path.exists(), "{}", path.display());
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_row_a_delayed_write_lands_after_the_first_pass_is_removed_by_the_second() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("gone");
    f.ingest_batch(&router, &json!({"post": [post]})).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    let stored =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(run_passes(&f).await, 1);
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );

    // A group commit that was already in flight lands after the first pass
    // (a retried insert ClickHouse accepts late).
    let request_id = orrery_core::ids::RequestId::new_v7();
    let now = Timestamp::now();
    f.ch.storage
        .write(orrery_storage::WriteBatch::of_events(
            f.scope,
            vec![orrery_core::run::RunEvent {
                identity: orrery_core::run::RunIdentity {
                    workspace_id: f.scope.workspace_id(),
                    project_id: project,
                    trace_id: stored.summary.trace_id,
                    run_id: run,
                    start_time: stored.summary.start_time,
                },
                event_id: orrery_core::ids::EventId::derive(request_id, 0),
                seq: 1,
                kind: orrery_core::run::EventKind::Start,
                event_time: now,
                received_at: now,
                source: orrery_core::run::EventSource::Langsmith,
                request_id,
                fields: orrery_core::run::RunFields::default(),
            }],
        ))
        .await
        .unwrap();
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_some()
    );

    assert_eq!(run_passes(&f).await, 1);
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none(),
        "the second pass removes what landed late"
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_delete_at_the_cap_with_a_cascade_finishes() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("doomed");
    let job_trace = RunId::new_v7();
    let (_, job_post) = (
        job_trace,
        root_run(job_trace, ago(25), "evaluators", "judge", "chain"),
    );
    f.ingest_batch(&router, &json!({"post": [post, job_post]}))
        .await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    // A job naming the trace wrote the judge trace, so the cascade adds a
    // trace to a delete already at the cap.
    let trace = TraceId::from_uuid(run.as_uuid());
    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "del:cap");
    job.grants = JobGrants {
        runs: vec![run],
        traces: vec![trace],
        trace: Some(orrery_core::job::TraceGrant {
            trace_id: TraceId::from_uuid(job_trace.as_uuid()),
            project: orrery_core::job::ProjectGrant::Name("evaluators".to_owned()),
            reference_example_id: None,
        }),
        ..JobGrants::default()
    };
    JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default())
        .enqueue(&f.scope, &[job])
        .await
        .unwrap();

    let mut ids = vec![run.to_string()];
    ids.extend((1..1000).map(|_| TraceId::new_v7().to_string()));
    let accepted = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": ids})),
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let deletion = uuid::Uuid::parse_str(accepted.body["id"].as_str().unwrap()).unwrap();

    run_passes(&f).await;
    let recorded =
        f.pg.meta
            .trace_deletions()
            .get(&f.scope, deletion)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(recorded.last_error, None);
    assert_eq!(recorded.passes, 1, "{recorded:?}");
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.ch.storage
            .get_run(&f.scope, job_trace, None)
            .await
            .unwrap()
            .is_none(),
        "the cascade's trace is removed too"
    );
    let tombstones = f
        .blob
        .list_tombstones(f.scope.workspace_id())
        .await
        .unwrap();
    assert!(
        tombstones.iter().any(|t| t.trace_ids.len() > 1000),
        "the follow-up tombstone lists the cascade"
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_background_pass_removes_rows_blobs_and_cascades() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (run, post) = traced("gone");
    let (keep, keep_post) = traced("kept");
    f.ingest_batch(&router, &json!({"post": [post, keep_post]}))
        .await;
    let trace = TraceId::from_uuid(run.as_uuid());
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;

    // The run has feedback from an evaluator job, and a queued job names it.
    let judge = RunId::new_v7();
    let judge_trace = TraceId::from_uuid(judge.as_uuid());
    let (_, judge_post) = {
        let mut body = root_run(judge, ago(20), "evaluators", "judge", "chain");
        body["trace_id"] = json!(judge.to_string());
        (judge, body)
    };
    f.ingest_batch(&router, &json!({"post": [judge_post]}))
        .await;
    let feedback = send(
        &router,
        request(
            Method::POST,
            "/api/v1/feedback",
            Some(&f.key),
            Some(&json!({"run_id": run.to_string(), "key": "score", "score": 1, "source_run_id": judge.to_string()})),
        ),
    )
    .await;
    assert_eq!(feedback.status, StatusCode::CREATED, "{}", feedback.body);

    let mut job = NewJob::new(JobKind::new("evaluate_run").unwrap(), "del:job");
    job.grants = JobGrants {
        runs: vec![run],
        traces: vec![trace],
        trace: Some(orrery_core::job::TraceGrant {
            trace_id: judge_trace,
            project: orrery_core::job::ProjectGrant::Name("evaluators".to_owned()),
            reference_example_id: None,
        }),
        ..JobGrants::default()
    };
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    queue.enqueue(&f.scope, &[job]).await.unwrap();

    // An annotation queue holds the run, and a dataset example was made
    // from it.
    let queue_id = send(
        &router,
        request(
            Method::POST,
            "/api/v1/annotation-queues",
            Some(&f.key),
            Some(&json!({"name": "q"})),
        ),
    )
    .await
    .body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let items = format!("/api/v1/annotation-queues/{queue_id}/items");
    let added = send(
        &router,
        request(
            Method::POST,
            &items,
            Some(&f.key),
            Some(&json!({"run_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let dataset = send(
        &router,
        request(
            Method::POST,
            "/api/v1/datasets",
            Some(&f.key),
            Some(&json!({"name": "kept"})),
        ),
    )
    .await
    .body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let example = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/datasets/{dataset}/examples"),
            Some(&f.key),
            Some(&json!({"examples": [{"inputs": {"q": 1}, "source_run_id": run.to_string()}]})),
        ),
    )
    .await;
    assert_eq!(example.status, StatusCode::CREATED, "{}", example.body);

    let live =
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .unwrap();
    let pointer = live
        .outputs
        .as_ref()
        .and_then(|p| p.pointer.clone())
        .expect("the outputs are offloaded");

    let accepted = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [run.to_string()]})),
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let id = accepted.body["id"].as_str().unwrap().to_owned();

    assert_eq!(run_passes(&f).await, 1);
    // The rows and blobs are gone; the other trace stays.
    assert!(
        f.ch.storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.ch.storage
            .get_run(&f.scope, keep, None)
            .await
            .unwrap()
            .is_some()
    );
    assert!(f.blob.fetch_payload(&f.scope, &pointer).await.is_err());
    // The judge trace and the feedback are gone too.
    assert!(
        f.ch.storage
            .get_run(&f.scope, judge, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.pg.meta
            .trace_deletions()
            .is_fenced(&f.scope, TraceId::from_uuid(judge.as_uuid()))
            .await
            .unwrap()
    );
    // The queued job naming it was cancelled.
    let jobs: Vec<(String,)> = sqlx::query_as("SELECT status FROM jobs")
        .fetch_all(f.pg.meta.pool())
        .await
        .unwrap();
    assert_eq!(jobs, vec![("cancelled".to_owned(),)]);

    // The queue item is gone, the example stays with a bare source id.
    let listed = send(&router, request(Method::GET, &items, Some(&f.key), None)).await;
    assert_eq!(listed.body["items"], json!([]), "{}", listed.body);
    let examples = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/datasets/{dataset}/examples"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(examples.status, StatusCode::OK, "{}", examples.body);
    assert_eq!(examples.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(examples.body["items"][0]["source_run_id"], run.to_string());

    // A second pass (for rows a ClickHouse retry delayed) finishes it.
    assert_eq!(run_passes(&f).await, 1);
    let status = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/trace-deletions/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(status.body["status"], "done", "{}", status.body);
    assert_eq!(status.body["passes"], 2);
    let _ = Timestamp::now();
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_edits_an_agent_is_replayed_from_go_with_their_trace() {
    let f = Fixture::new().await;
    let router = f.router();
    let admin_key = admin(&f).await;
    let (doomed, doomed_post) = traced("doomed");
    let (kept, kept_post) = traced("kept");
    f.ingest_batch(&router, &json!({"post": [doomed_post, kept_post]}))
        .await;
    let edit = |run: RunId| json!({"trace_id": run, "run_id": run, "inputs": {"question": "mine"}});
    let mut replays = Vec::new();
    for run in [doomed, kept] {
        let body = edit(run);
        let created = send(
            &router,
            request(Method::POST, "/api/v1/replays", Some(&f.key), Some(&body)),
        )
        .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        replays.push(created.body["id"].as_str().unwrap().to_owned());
    }
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "app")
            .await
            .unwrap()
            .unwrap()
            .id;
    let accepted = send(
        &router,
        request(
            Method::POST,
            "/api/v1/traces/delete",
            Some(&admin_key),
            Some(&json!({"project_id": project.to_string(), "trace_ids": [doomed.to_string()]})),
        ),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);

    // From the acknowledgement on, no new edit of it is taken, although its
    // rows are still readable.
    let late = send(
        &router,
        request(
            Method::POST,
            "/api/v1/replays",
            Some(&f.key),
            Some(&edit(doomed)),
        ),
    )
    .await;
    assert_eq!(late.status, StatusCode::NOT_FOUND, "{}", late.body);

    assert_eq!(run_passes(&f).await, 1);
    for (id, status) in replays.iter().zip([StatusCode::NOT_FOUND, StatusCode::OK]) {
        let uri = format!("/api/v1/replays/{id}");
        let read = send(&router, request(Method::GET, &uri, Some(&f.key), None)).await;
        assert_eq!(read.status, status, "{}", read.body);
    }
    f.drop().await;
}
