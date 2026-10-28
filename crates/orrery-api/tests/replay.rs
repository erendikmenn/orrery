//! Replay equivalence (`docs/architecture.md` section 13): requests
//! ingested through the HTTP paths of both protocols, then the raw archive
//! replayed into a fresh ClickHouse database, give the same merged runs,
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
use serde_json::json;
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
    let live_feedback =
        f.ch.storage
            .list_feedback(&f.scope, &FeedbackQuery::for_runs(vec![root]))
            .await
            .unwrap();
    assert_eq!(live_feedback.items.len(), 1);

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
        .replay_workspace(f.scope.workspace_id())
        .await
        .unwrap();
    replayer.shutdown().await;
    assert_eq!(report.records, 7, "{report:?}");
    assert_eq!(report.written, 6, "{report:?}");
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
        .list_feedback(&f.scope, &FeedbackQuery::for_runs(vec![root]))
        .await
        .unwrap();
    assert_eq!(replayed_feedback.items, live_feedback.items);
    let otel = run_id(otel_trace, otel_chat);
    assert!(rebuilt.iter().any(|d| d.summary.id == otel));

    // A second replay into a database that holds the events is refused
    // by `orrery replay`; replaying the same records again changes no
    // field (only the event counts).
    fresh.drop().await;
    f.drop().await;
}

/// Every run of `projects` in `range`, ordered by id.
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
