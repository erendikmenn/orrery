//! Replay equivalence (`docs/architecture.md` section 13): requests
//! ingested through the HTTP paths of both protocols, and feedback created,
//! changed and deleted through both APIs, then the raw archive replayed
//! into a fresh ClickHouse database, give the same merged runs,
//! attachments and feedback.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use orrery_core::feedback::FeedbackQuery;
use orrery_core::ids::RunId;
use orrery_core::pricing::UsdPerMillion;
use orrery_core::query::{RunQuery, TimeRange};
use orrery_ingest::testing::otlp::{
    attributes, request as otlp_request, run_id, span, span_id, trace_id,
};
use orrery_ingest::testing::{Multipart, dotted_order, zstd};
use orrery_ingest::{Ingest, IngestConfig, IngestStores};
use orrery_meta::NewModelPrice;
use orrery_storage::testing::TestClickHouse;
use orrery_storage::{RunKey, Storage};
use serde_json::{Value, json};
use support::{Child, Fixture, ago, child_run, ended, export_otlp, request, root_run, send, usage};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_replayed_archive_rebuilds_the_same_runs_and_feedback() {
    let f = Fixture::new().await;
    let router = f.router();
    // Costs are computed at ingest; replay prices as of each receive time.
    f.pg.meta
        .model_prices()
        .create(
            &f.scope,
            &NewModelPrice {
                provider: None,
                model_pattern: "^replay-model$".to_owned(),
                input: UsdPerMillion::parse("1").unwrap(),
                output: UsdPerMillion::parse("2").unwrap(),
                input_details: BTreeMap::new(),
                output_details: BTreeMap::new(),
                valid_from: None,
                priority: 0,
            },
        )
        .await
        .unwrap();
    f.ingest.reload_prices().await.unwrap();

    // 1. A zstd multipart request: a root, an llm child with usage and a
    // model, an attachment, and a feedback part.
    let root = RunId::new_v7();
    let llm = RunId::new_v7();
    let start = ago(30);
    let root_order = dotted_order(None, start, root);
    let child = Child {
        id: llm,
        trace: root,
        parent: root,
        parent_order: &root_order,
        start: ago(29),
    };
    let mut llm_run = ended(
        child_run(&child, "replay", "llm", "llm"),
        500,
        &usage(1_000, 200),
        None,
    );
    llm_run["extra"] = json!({"metadata": {"ls_model_name": "replay-model"}});
    let feedback_id = uuid::Uuid::now_v7();
    let multipart = Multipart::new()
        .json(
            &format!("post.{root}"),
            &ended(
                root_run(root, start, "replay", "root", "chain"),
                2_000,
                &json!({"a": 1}),
                None,
            ),
        )
        .json(&format!("post.{llm}"), &llm_run)
        .part(
            &format!("attachment.{llm}.notes"),
            "text/plain",
            b"replayed bytes",
        )
        .json(
            &format!("feedback.{feedback_id}"),
            &json!({"id": feedback_id.to_string(), "run_id": root.to_string(),
                    "trace_id": root.to_string(), "key": "quality", "score": 0.5}),
        );
    let content_type = multipart.content_type();
    let answer = send(
        &router,
        Request::post("/langsmith/runs/multipart")
            .header("x-api-key", &f.key)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_ENCODING, "zstd")
            .body(Body::from(zstd(&multipart.finish())))
            .unwrap(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);

    // 2. A batch, a single create, its duplicate (409) and a patch.
    let batched = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [root_run(batched, ago(20), "replay", "batched", "chain")], "patch": []}),
    )
    .await;
    let single = RunId::new_v7();
    let create = root_run(single, ago(10), "replay", "single", "tool");
    for expected in [StatusCode::ACCEPTED, StatusCode::CONFLICT] {
        let answer = send(
            &router,
            request(Method::POST, "/langsmith/runs", Some(&f.key), Some(&create)),
        )
        .await;
        assert_eq!(answer.status, expected, "{}", answer.body);
    }
    let patch = ended(create.clone(), 300, &json!({"done": true}), Some("boom"));
    let answer = send(
        &router,
        request(
            Method::PATCH,
            &format!("/langsmith/runs/{single}"),
            Some(&f.key),
            Some(&patch),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);

    // 3. OTLP over HTTP, protobuf and JSON.
    let (otel_trace, otel_root, otel_chat) = (trace_id(), span_id(), span_id());
    let export = otlp_request(
        attributes(&[("service.name", json!("svc"))]),
        vec![
            span(
                otel_trace,
                otel_root,
                None,
                "agent",
                ago(8),
                Some(ago(1)),
                attributes(&[]),
            ),
            span(
                otel_trace,
                otel_chat,
                Some(otel_root),
                "chat replay-model",
                ago(7),
                Some(ago(2)),
                attributes(&[
                    ("gen_ai.operation.name", json!("chat")),
                    ("gen_ai.request.model", json!("replay-model")),
                    ("gen_ai.usage.input_tokens", json!(10)),
                    ("gen_ai.usage.output_tokens", json!(5)),
                ]),
            ),
        ],
    );
    export_otlp(&router, &f.key, "replay-otel", &export).await;
    let json_span = span_id();
    let json_trace = trace_id();
    let body = json!({"resourceSpans": [{"scopeSpans": [{"spans": [{
        "traceId": hex(&json_trace), "spanId": hex(&json_span), "name": "json span",
        "startTimeUnixNano": nanos(ago(6)), "endTimeUnixNano": nanos(ago(5)),
    }]}]}]});
    let answer = send(
        &router,
        Request::post("/v1/traces")
            .header("x-api-key", &f.key)
            .header("langsmith-project", "replay-otel")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{:?}", answer.bytes);

    // 4. Feedback changes through both APIs: creates (also before the
    // run arrives, and on the project), updates and deletes.
    let langsmith = |method: Method, path: String, body: Option<serde_json::Value>| {
        let router = router.clone();
        let key = f.key.clone();
        async move {
            let answer = send(&router, request(method, &path, Some(&key), body.as_ref())).await;
            assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
            answer.body
        }
    };
    let replay_project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "replay")
            .await
            .unwrap()
            .unwrap()
            .id;
    let scored = uuid::Uuid::now_v7();
    langsmith(
        Method::POST,
        "/langsmith/feedback".to_owned(),
        Some(
            json!({"id": scored.to_string(), "run_id": batched.to_string(),
                    "key": "helpfulness", "score": 1}),
        ),
    )
    .await;
    langsmith(
        Method::PATCH,
        format!("/langsmith/feedback/{scored}"),
        Some(json!({"comment": "revised", "value": "high"})),
    )
    .await;
    let early = uuid::Uuid::now_v7();
    langsmith(
        Method::POST,
        "/langsmith/feedback".to_owned(),
        Some(
            json!({"id": early.to_string(), "run_id": RunId::new_v7().to_string(),
                    "key": "helpfulness", "score": 0}),
        ),
    )
    .await;
    langsmith(
        Method::POST,
        "/langsmith/feedback".to_owned(),
        Some(
            json!({"id": uuid::Uuid::now_v7().to_string(), "key": "f1", "score": 0.5,
                    "session_id": replay_project.to_string()}),
        ),
    )
    .await;
    // Without an id: the server assigns the request's, which the archive
    // records, so the replay assigns the same.
    langsmith(
        Method::POST,
        "/langsmith/feedback".to_owned(),
        Some(json!({"run_id": batched.to_string(), "key": "assigned", "score": 1})),
    )
    .await;
    let dropped = uuid::Uuid::now_v7();
    langsmith(
        Method::POST,
        "/langsmith/feedback".to_owned(),
        Some(json!({"id": dropped.to_string(), "run_id": single.to_string(), "key": "x"})),
    )
    .await;
    langsmith(
        Method::DELETE,
        format!("/langsmith/feedback/{dropped}"),
        None,
    )
    .await;
    let orrery = |method: Method, path: String, body: Option<serde_json::Value>| {
        let router = router.clone();
        let key = f.key.clone();
        async move {
            let answer = send(&router, request(method, &path, Some(&key), body.as_ref())).await;
            assert!(answer.status.is_success(), "{path}: {}", answer.body);
            answer.body
        }
    };
    let accuracy = orrery(
        Method::POST,
        "/api/v1/feedback".to_owned(),
        Some(json!({"run_id": single, "key": "accuracy", "score": true, "source_type": "app"})),
    )
    .await;
    let accuracy = accuracy["id"].as_str().unwrap().to_owned();
    orrery(
        Method::PATCH,
        format!("/api/v1/feedback/{accuracy}"),
        Some(json!({"score": false, "correction": {"answer": "x"}})),
    )
    .await;
    let removed = orrery(
        Method::POST,
        "/api/v1/feedback".to_owned(),
        Some(json!({"project_id": replay_project, "thread_id": "t", "key": "thread"})),
    )
    .await;
    let removed = removed["id"].as_str().unwrap().to_owned();
    orrery(Method::DELETE, format!("/api/v1/feedback/{removed}"), None).await;

    // What the live store holds.
    let projects: Vec<_> = ["replay", "replay-otel"]
        .iter()
        .map(|name| async {
            f.pg.meta
                .projects()
                .get_by_name(&f.scope, name)
                .await
                .unwrap()
                .unwrap()
                .id
        })
        .collect();
    let mut project_ids = Vec::new();
    for project in projects {
        project_ids.push(project.await);
    }
    let range = TimeRange {
        from: ago(3_600),
        to: ago(-3_600),
    };
    let live_keys = run_keys(&f.ch.storage, f.scope, &project_ids, range).await;
    assert_eq!(live_keys.len(), 7, "{live_keys:?}");
    let mut live = f.ch.storage.get_runs(&f.scope, &live_keys).await.unwrap();
    live.sort_by_key(|d| d.summary.id);
    let llm_detail = live.iter().find(|d| d.summary.id == llm).unwrap();
    assert!(llm_detail.summary.cost.total_cost.is_some());
    assert_eq!(llm_detail.attachments.len(), 1);
    let every_entry = FeedbackQuery {
        limit: 100,
        ..FeedbackQuery::for_runs(Vec::new())
    };
    let live_feedback =
        f.ch.storage
            .list_feedback(&f.scope, &every_entry)
            .await
            .unwrap();
    assert_eq!(live_feedback.items.len(), 6, "{:?}", live_feedback.items);

    // Replay the archive into a fresh database.
    let fresh = TestClickHouse::create().await;
    let replayer = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: f.pg.meta.clone(),
            blob: f.blob.clone(),
            archive: Arc::clone(&f.archive),
        },
        IngestConfig::default(),
    );
    replayer.reload_prices().await.unwrap();
    let report = replayer
        .replay_workspace(f.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    replayer.shutdown().await;
    assert_eq!(report.records, 26, "{report:?}");
    assert_eq!(report.written, 18, "{report:?}");
    assert_eq!(
        report
            .skipped
            .get("feedback is materialized in companion records"),
        Some(&7)
    );
    assert_eq!(report.duplicates, 1, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");

    // The same runs, field for field: events, seq, costs, attachments.
    let replayed_keys = run_keys(&fresh.storage, f.scope, &project_ids, range).await;
    assert_eq!(replayed_keys, live_keys);
    let mut rebuilt = fresh
        .storage
        .get_runs(&f.scope, &replayed_keys)
        .await
        .unwrap();
    rebuilt.sort_by_key(|d| d.summary.id);
    assert_eq!(rebuilt, live);
    let replayed_feedback = fresh
        .storage
        .list_feedback(&f.scope, &every_entry)
        .await
        .unwrap();
    assert_eq!(replayed_feedback.items, live_feedback.items);
    let versions = |items: &[orrery_core::feedback::Feedback]| {
        items.iter().map(|f| (f.id, f.version)).collect::<Vec<_>>()
    };
    assert_eq!(
        versions(&replayed_feedback.items),
        versions(&live_feedback.items)
    );
    for deleted in [dropped.to_string(), removed] {
        let id = deleted.parse().unwrap();
        assert!(
            fresh
                .storage
                .get_feedback(&f.scope, id)
                .await
                .unwrap()
                .is_none()
        );
    }
    let entry = |id: uuid::Uuid| {
        replayed_feedback
            .items
            .iter()
            .find(|f| f.id.as_uuid() == id)
            .unwrap()
    };
    assert_eq!(entry(scored).comment.as_deref(), Some("revised"));
    assert_eq!(entry(early).project_id, None, "its run never arrived");
    let otel = run_id(otel_trace, otel_chat);
    assert!(rebuilt.iter().any(|d| d.summary.id == otel));

    // A second replay into a database that holds the events is refused
    // by `orrery replay`; replaying the same records again changes no
    // field (only the event counts).
    fresh.drop().await;
    f.drop().await;
}

/// Every run of `projects` in `range`, ordered by id.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_leaves_deleted_projects_deleted_and_creates_none() {
    let f = Fixture::new().await;
    let router = f.router();
    let ingest = |name: &str, id: RunId| {
        let body = json!({"post": [ended(
            root_run(id, ago(30), name, "root", "chain"),
            100,
            &json!({"a": 1}),
            None,
        )]});
        let router = router.clone();
        let key = f.key.clone();
        async move {
            let answer = send(
                &router,
                request(
                    Method::POST,
                    "/langsmith/runs/batch",
                    Some(&key),
                    Some(&body),
                ),
            )
            .await;
            assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
        }
    };
    // Named, then deleted; the same name then reused by a new project.
    let (gone, reborn, kept) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    ingest("replay-deleted", gone).await;
    ingest("replay-kept", kept).await;
    let projects = f.pg.meta.projects();
    let deleted = projects
        .get_by_name(&f.scope, "replay-deleted")
        .await
        .unwrap()
        .unwrap();
    assert!(projects.delete(&f.scope, deleted.id).await.unwrap());
    f.ingest.forget_project(&f.scope, deleted.id);
    ingest("replay-deleted", reborn).await;
    let live = projects
        .get_by_name(&f.scope, "replay-deleted")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(live.id, deleted.id);
    // Named once more and deleted for good: nothing is live under the name.
    let (removed, removed_project) = (RunId::new_v7(), "replay-removed");
    ingest(removed_project, removed).await;
    let single = RunId::new_v7();
    let answer = send(
        &router,
        request(
            Method::POST,
            "/langsmith/runs",
            Some(&f.key),
            Some(&root_run(single, ago(20), removed_project, "one", "chain")),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let removed_id = projects
        .get_by_name(&f.scope, removed_project)
        .await
        .unwrap()
        .unwrap()
        .id;
    assert!(projects.delete(&f.scope, removed_id).await.unwrap());
    f.ingest.forget_project(&f.scope, removed_id);

    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM projects WHERE workspace_id = $1")
            .bind(f.scope.workspace_id().as_uuid())
            .fetch_one(f.pg.meta.pool())
            .await
            .unwrap()
    };
    let before = count().await;
    let fresh = TestClickHouse::create().await;
    let replayer = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: f.pg.meta.clone(),
            blob: f.blob.clone(),
            archive: Arc::clone(&f.archive),
        },
        IngestConfig::default(),
    );
    let report = replayer
        .replay_workspace(f.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    replayer.shutdown().await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.skipped.get("project deleted since"), Some(&1));

    assert_eq!(count().await, before, "replay created a project");
    assert!(
        projects
            .get_by_name(&f.scope, removed_project)
            .await
            .unwrap()
            .is_none()
    );
    let read = |run| fresh.storage.get_run(&f.scope, run, None);
    assert!(read(gone).await.unwrap().is_none());
    assert!(read(removed).await.unwrap().is_none());
    assert!(read(single).await.unwrap().is_none());
    assert_eq!(
        read(reborn).await.unwrap().unwrap().summary.project_id,
        live.id
    );
    assert!(read(kept).await.unwrap().is_some());
    fresh.drop().await;
    f.drop().await;
}

/// A replayer into a fresh ClickHouse database over `f`'s archive.
async fn replay(f: &Fixture) -> (TestClickHouse, orrery_ingest::ReplayReport) {
    let fresh = TestClickHouse::create().await;
    let replayer = Ingest::start(
        IngestStores {
            storage: Arc::new(fresh.storage.clone()),
            meta: f.pg.meta.clone(),
            blob: f.blob.clone(),
            archive: Arc::clone(&f.archive),
        },
        IngestConfig::default(),
    );
    let report = replayer
        .replay_workspace(f.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    replayer.shutdown().await;
    assert!(report.failed.is_empty(), "{report:?}");
    (fresh, report)
}

/// What `RunTree.patch` sends, naming the project as `project` says.
fn late_patch(id: RunId, start: orrery_core::time::Timestamp, project: Option<&str>) -> Value {
    let mut patch = json!({
        "id": id, "trace_id": id, "dotted_order": dotted_order(None, start, id),
        "end_time": orrery_core::time::Timestamp::now(), "outputs": {"a": 1},
    });
    if let Some(project) = project {
        patch["session_name"] = json!(project);
    }
    patch
}

async fn delete_project(f: &Fixture, name: &str) -> orrery_core::ids::ProjectId {
    let projects = f.pg.meta.projects();
    let id = projects
        .get_by_name(&f.scope, name)
        .await
        .unwrap()
        .unwrap()
        .id;
    assert!(projects.delete(&f.scope, id).await.unwrap());
    f.ingest.forget_project(&f.scope, id);
    id
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_drops_every_update_of_a_run_whose_create_it_refused() {
    let f = Fixture::new().await;
    let router = f.router();
    let start = ago(30);
    let (before, after, named, reborn) = (
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    for run in [before, after, named] {
        let body = json!({"post": [root_run(run, start, "refused", "root", "chain")]});
        f.ingest_batch(&router, &body).await;
    }
    let reborn_body = json!({"post": [root_run(reborn, start, "refused-reborn", "root", "chain")]});
    f.ingest_batch(&router, &reborn_body).await;

    // A project-less patch received before the deletion and one after it.
    let body = json!({"patch": [late_patch(before, start, None)]});
    f.ingest_batch(&router, &body).await;
    let tombstone = delete_project(&f, "refused").await;
    let body = json!({"patch": [late_patch(after, start, None)]});
    f.ingest_batch(&router, &body).await;
    // Named, and with the name not recreated: nothing live to land in.
    let body = json!({"patch": [late_patch(named, start, Some("refused"))]});
    f.ingest_batch(&router, &body).await;
    assert!(
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "refused")
            .await
            .unwrap()
            .is_none()
    );
    // Named, with the name alive again under a new project.
    let reborn_tombstone = delete_project(&f, "refused-reborn").await;
    let fresh_run = RunId::new_v7();
    let body = json!({"post": [root_run(fresh_run, ago(1), "refused-reborn", "new", "chain")]});
    f.ingest_batch(&router, &body).await;
    let live =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "refused-reborn")
            .await
            .unwrap()
            .unwrap();
    assert_ne!(live.id, reborn_tombstone);
    let body = json!({"patch": [late_patch(reborn, start, Some("refused-reborn"))]});
    f.ingest_batch(&router, &body).await;
    // Live, each run completed under its tombstone.
    for (run, project) in [
        (before, tombstone),
        (after, tombstone),
        (named, tombstone),
        (reborn, reborn_tombstone),
    ] {
        let stored = f.ch.storage.get_run(&f.scope, run, None).await.unwrap();
        assert_eq!(stored.unwrap().summary.project_id, project);
    }

    let (fresh, report) = replay(&f).await;
    assert_eq!(
        report.skipped.get("project deleted since"),
        Some(&4),
        "{report:?}"
    );
    for run in [before, after, named, reborn] {
        let replayed = fresh.storage.get_run(&f.scope, run, None).await.unwrap();
        assert!(replayed.is_none(), "{run} survived the replay");
    }
    let default =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "default")
            .await
            .unwrap()
            .unwrap();
    let range = TimeRange {
        from: ago(3_600),
        to: ago(-60),
    };
    assert!(
        run_keys(&fresh.storage, f.scope, &[default.id], range)
            .await
            .is_empty()
    );
    let keys = run_keys(&fresh.storage, f.scope, &[live.id], range).await;
    assert_eq!(keys.len(), 1, "a fragment in the live project: {keys:?}");
    assert_eq!(keys[0].run_id, fresh_run);
    fresh.drop().await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_resolves_a_patch_before_its_post_and_sends_a_true_orphan_to_default() {
    let f = Fixture::new().await;
    let router = f.router();
    let start = ago(30);
    let (early, orphan) = (RunId::new_v7(), RunId::new_v7());
    // The patch is received first: its project is known only from the post
    // that follows, later in the archive.
    let body = json!({"patch": [late_patch(early, start, None)]});
    f.ingest_batch(&router, &body).await;
    let post = json!({"post": [root_run(early, start, "ordered", "root", "chain")]});
    f.ingest_batch(&router, &post).await;
    let body = json!({"patch": [late_patch(orphan, start, None)]});
    f.ingest_batch(&router, &body).await;

    let (fresh, report) = replay(&f).await;
    assert_eq!(report.skipped.get("project deleted since"), None);
    let ordered =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "ordered")
            .await
            .unwrap()
            .unwrap();
    let default =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "default")
            .await
            .unwrap()
            .unwrap();
    let range = TimeRange {
        from: ago(3_600),
        to: ago(-60),
    };
    let keys = run_keys(&fresh.storage, f.scope, &[ordered.id], range).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].run_id, early);
    let stored = fresh.storage.get_run(&f.scope, early, None).await.unwrap();
    let stored = stored.unwrap();
    assert_eq!(stored.summary.project_id, ordered.id);
    assert!(stored.outputs.is_some(), "the patch reached its run");
    let keys = run_keys(&fresh.storage, f.scope, &[default.id], range).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].run_id, orphan);
    fresh.drop().await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_outlives_a_run_that_a_replay_omits() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    let body = json!({"post": [root_run(run, ago(30), "omitted", "root", "chain")]});
    f.ingest_batch(&router, &body).await;
    delete_project(&f, "omitted").await;
    let feedback = json!({"run_id": run, "key": "after", "score": 1});
    let written = send(
        &router,
        request(
            Method::POST,
            "/api/v1/feedback",
            Some(&f.key),
            Some(&feedback),
        ),
    )
    .await;
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
    let id = written.body["id"].as_str().unwrap().parse().unwrap();

    let (fresh, _) = replay(&f).await;
    assert!(
        fresh
            .storage
            .get_run(&f.scope, run, None)
            .await
            .unwrap()
            .is_none()
    );
    let kept = fresh.storage.get_feedback(&f.scope, id).await.unwrap();
    assert_eq!(kept.unwrap().run_id, Some(run));
    fresh.drop().await;
    f.drop().await;
}

async fn run_keys(
    storage: &dyn Storage,
    scope: orrery_core::ids::WorkspaceScope,
    projects: &[orrery_core::ids::ProjectId],
    range: TimeRange,
) -> Vec<RunKey> {
    let query = RunQuery {
        limit: 200,
        include_feedback_stats: false,
        ..RunQuery::new(projects.to_vec(), range)
    };
    let page = storage.query_runs(&scope, &query).await.unwrap();
    let mut keys: Vec<RunKey> = page
        .items
        .iter()
        .map(|r| RunKey {
            trace_id: r.trace_id,
            run_id: r.id,
        })
        .collect();
    keys.sort_by_key(|k| k.run_id);
    keys
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn nanos(time: orrery_core::time::Timestamp) -> String {
    (i128::from(time.as_micros()) * 1_000).to_string()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn replay_finds_a_renamed_project_by_the_name_it_had_then() {
    // A run named project P by `session_name`; P was renamed, and a run
    // sent under the old name then created a new project. Replay puts
    // each run where live ingest did (data-model 8.4).
    let f = Fixture::new().await;
    let router = f.router();
    let post = async |name: &str, id: RunId| {
        let body = json!({"post": [ended(root_run(id, ago(30), name, "root", "chain"), 100,
            &json!({"a": 1}), None)]});
        let answer = send(
            &router,
            request(
                Method::POST,
                "/langsmith/runs/batch",
                Some(&f.key),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    };
    let (before, after) = (RunId::new_v7(), RunId::new_v7());
    post("lifecycle", before).await;
    let projects = f.pg.meta.projects();
    let first = projects
        .get_by_name(&f.scope, "lifecycle")
        .await
        .unwrap()
        .unwrap();
    let renamed = send(
        &router,
        request(
            Method::PATCH,
            &format!("/api/v1/projects/{}", first.id),
            Some(&f.key),
            Some(&json!({"name": "lifecycle-renamed"})),
        ),
    )
    .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    post("lifecycle", after).await;
    let second = projects
        .get_by_name(&f.scope, "lifecycle")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(second.id, first.id);
    let live = |run| f.ch.storage.get_run(&f.scope, run, None);
    assert_eq!(
        live(before).await.unwrap().unwrap().summary.project_id,
        first.id
    );

    let (fresh, report) = replay(&f).await;
    assert!(report.skipped.is_empty(), "{report:?}");
    let read = |run| fresh.storage.get_run(&f.scope, run, None);
    assert_eq!(
        read(before).await.unwrap().unwrap().summary.project_id,
        first.id
    );
    assert_eq!(
        read(after).await.unwrap().unwrap().summary.project_id,
        second.id
    );
    fresh.drop().await;
    f.drop().await;
}
