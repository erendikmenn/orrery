//! LangSmith ingest against real ClickHouse and Postgres and a file blob
//! store (`docs/contracts/langsmith-compat.md` sections 2 to 4).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Each test is one scenario from request to stored state, which reads
// best as one function.
#![allow(clippy::too_many_lines)]

mod common;

use std::time::Duration;

use orrery_blob::ArchiveProtocol;
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId};
use orrery_core::run::{RunStatus, RunType};
use orrery_core::time::Timestamp;
use orrery_ingest::testing::{Multipart, dotted_order, gzip, zstd};
use orrery_ingest::{IngestConfig, IngestError, RejectReason};
use orrery_storage::Storage as _;
use serde_json::{Value, json};

use crate::common::{Harness, chunked, json};

fn now_minus(seconds: i64) -> Timestamp {
    Timestamp::now().saturating_add_micros(-seconds * 1_000_000)
}

fn rfc(time: Timestamp) -> String {
    time.to_rfc3339()
}

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn multipart_runs_round_trip_with_offload_attachments_and_feedback() {
    let h = Harness::new().await;
    let (root, child) = (RunId::new_v7(), RunId::new_v7());
    let trace = TraceId::from_uuid(root.as_uuid());
    let (root_start, child_start) = (now_minus(10), now_minus(9));
    let root_order = dotted_order(None, root_start, root);
    let child_order = dotted_order(Some(&root_order), child_start, child);
    let big_input = json!({"document": "lorem ipsum ".repeat(8_000)});
    let feedback_id = FeedbackId::new_v7();
    let common =
        |id: RunId, order: &str, parent: Option<RunId>, name: &str, run_type: &str, start| {
            json!({
                "id": id.to_string(), "trace_id": trace.to_string(), "dotted_order": order,
                "parent_run_id": parent.map(|p| p.to_string()), "name": name,
                "run_type": run_type, "start_time": rfc(start), "session_name": "proj-a",
            })
        };
    let mut root_end = common(root, &root_order, None, "root", "chain", root_start);
    root_end["end_time"] = json!(rfc(now_minus(1)));
    let mut child_end = common(child, &child_order, Some(root), "llm", "llm", child_start);
    child_end["end_time"] = json!(rfc(now_minus(2)));
    let body = Multipart::new()
        .json(&format!("post.{root}"), &common(root, &root_order, None, "root", "chain", root_start))
        .json(&format!("post.{root}.inputs"), &big_input)
        .json(
            &format!("post.{root}.extra"),
            &json!({"metadata": {"thread_id": "t-1"}}),
        )
        .json(&format!("post.{child}"), &common(child, &child_order, Some(root), "llm", "llm", child_start))
        .json(&format!("post.{child}.inputs"), &json!({"prompt": "hi"}))
        .part(&format!("attachment.{child}.image"), "image/png; length=4", b"\x89PNG")
        .json(&format!("patch.{child}"), &child_end)
        .json(
            &format!("patch.{child}.outputs"),
            &json!({"text": "hello", "usage_metadata": {"input_tokens": 5, "output_tokens": 2}}),
        )
        .json(
            &format!("patch.{child}.extra"),
            &json!({"metadata": {"ls_model_name": "m-1", "ls_provider": "openrouter"}}),
        )
        .json(&format!("patch.{root}"), &root_end)
        .json(&format!("patch.{root}.outputs"), &json!({"answer": 42}))
        .json(
            &format!("feedback.{feedback_id}"),
            &json!({"run_id": child.to_string(), "trace_id": trace.to_string(), "key": "score", "score": 1}),
        );
    let content_type = body.content_type();
    let raw = zstd(&body.finish());
    let outcome = h
        .ingest
        .multipart(
            h.info(
                "/langsmith/runs/multipart",
                Some(&content_type),
                Some("zstd"),
            ),
            chunked(&raw),
        )
        .await
        .unwrap();
    assert_eq!(
        (outcome.accepted, outcome.rejected, outcome.feedback),
        (4, 0, 1)
    );

    let project = h.project("proj-a").await.unwrap();
    let child_run = h.run(child).await.unwrap();
    let summary = &child_run.summary;
    assert_eq!(summary.project_id, project);
    assert_eq!(summary.trace_id, trace);
    assert_eq!(summary.parent_run_id, Some(root));
    assert_eq!(summary.name.as_deref(), Some("llm"));
    assert_eq!(summary.run_type, Some(RunType::new("llm")));
    assert_eq!(summary.status, RunStatus::Success);
    assert_eq!(summary.dotted_order.as_deref(), Some(child_order.as_str()));
    assert_eq!(summary.start_time, child_start);
    assert_eq!(
        (
            summary.tokens.prompt_tokens,
            summary.tokens.completion_tokens,
            summary.tokens.total_tokens
        ),
        (Some(5), Some(2), Some(7))
    );
    assert_eq!(summary.model.as_deref(), Some("m-1"));
    assert_eq!(summary.provider.as_deref(), Some("openrouter"));
    assert_eq!(
        json(&child_run.inputs.unwrap().text),
        json!({"prompt": "hi"})
    );
    assert_eq!(child_run.attachments.len(), 1);
    let attachment = &child_run.attachments[0];
    assert_eq!(
        (attachment.name.as_str(), attachment.content_type.as_str()),
        ("image", "image/png")
    );
    assert_eq!(
        attachment.blake3,
        blake3::hash(b"\x89PNG").to_hex().as_str()
    );
    assert_eq!(
        child_run.summary.feedback_stats.as_ref().unwrap()["score"].n,
        1
    );

    // The root's inputs are over 64 KiB: offloaded with a preview.
    let root_run = h.run(root).await.unwrap();
    assert!(root_run.summary.is_root);
    assert_eq!(root_run.summary.thread_id.as_deref(), Some("t-1"));
    assert_eq!(json(&root_run.outputs.unwrap().text), json!({"answer": 42}));
    let inputs = root_run.inputs.unwrap();
    let pointer = inputs.pointer.expect("offloaded");
    assert_eq!(inputs.text.len(), 8_192);
    let full = h.blob.fetch_payload(&h.scope, &pointer).await.unwrap();
    assert_eq!(json(&full), big_input);

    let feedback =
        h.ch.storage
            .get_feedback(&h.scope, feedback_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(feedback.run_id, Some(child));

    // The raw request is in the archive, as received.
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let mut records = Vec::new();
    for segment in &segments {
        records.extend(h.blob.read_archive_segment(segment).await.unwrap());
    }
    assert_eq!(records.len(), 2);
    let record = records
        .iter()
        .find(|r| r.envelope.protocol == ArchiveProtocol::LangsmithMultipart)
        .unwrap();
    let envelope = &record.envelope;
    assert!(envelope.feedback_materialized);
    assert_eq!(
        records
            .iter()
            .filter(|r| r.envelope.protocol == ArchiveProtocol::OrreryFeedback)
            .count(),
        1
    );
    assert_eq!(envelope.protocol, ArchiveProtocol::LangsmithMultipart);
    assert_eq!(envelope.content_encoding.as_deref(), Some("zstd"));
    // Four operations, then the feedback entry.
    assert_eq!(envelope.seq_count, 5);
    assert_eq!(envelope.path, "/langsmith/runs/multipart");
    assert_eq!(&record.body[..], &raw[..]);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn invalid_operations_are_dropped_and_the_rest_is_stored() {
    let h = Harness::new().await;
    let start = now_minus(5);
    let root = |id: RunId| {
        json!({
            "id": id.to_string(), "trace_id": id.to_string(),
            "dotted_order": dotted_order(None, start, id), "name": "ok",
            "run_type": "chain", "start_time": rfc(start),
        })
    };
    let good = RunId::new_v7();
    let mut bad_order = root(RunId::new_v7());
    bad_order["dotted_order"] = json!(dotted_order(None, start, RunId::new_v7()));
    let mut unknown_project = root(RunId::new_v7());
    unknown_project["session_id"] = json!(ProjectId::new_v7().to_string());
    let old = RunId::new_v7();
    let old_start = now_minus(500 * 24 * 3600);
    let too_old = json!({
        "id": old.to_string(), "trace_id": old.to_string(),
        "dotted_order": dotted_order(None, old_start, old), "start_time": rfc(old_start),
    });
    let mut wrong_type = root(RunId::new_v7());
    wrong_type["name"] = json!(5);
    let unknown_run = json!({"id": RunId::new_v7().to_string(), "end_time": rfc(start)});
    let body = json!({
        "post": [root(good), bad_order, unknown_project, too_old, wrong_type, 7],
        "patch": [unknown_run],
    });
    let outcome = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", Some("application/json"), None),
            chunked(&bytes(&body)),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (1, 6));
    let counters = h.ingest.counters();
    for reason in [
        RejectReason::InvalidDottedOrder,
        RejectReason::UnknownProject,
        RejectReason::OutOfWindow,
        RejectReason::InvalidField,
        RejectReason::InvalidJson,
        RejectReason::UnknownRun,
    ] {
        assert_eq!(counters.rejected(reason), 1, "{reason:?}");
    }
    let stored = h.run(good).await.unwrap();
    assert_eq!(
        stored.summary.project_id,
        h.project("default").await.unwrap()
    );
    assert!(h.run(old).await.is_none());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lenient_json_keeps_nul_and_replaces_lone_surrogates() {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    let start = now_minus(1);
    // What JSON.stringify writes for "😀".slice(0, 1), and a NUL.
    let lone = ["\\", "ud83d"].concat();
    let nul = ["\\", "u0000"].concat();
    let body = format!(
        r#"{{"post": [{{"id": "{id}", "trace_id": "{id}", "dotted_order": "{order}",
            "start_time": "{start}", "name": "cut{lone}",
            "inputs": {{"text": "a{nul}b", "cut": "x{lone}"}}}}]}}"#,
        order = dotted_order(None, start, id),
        start = rfc(start),
    );
    let outcome = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", None, None),
            chunked(body.as_bytes()),
        )
        .await
        .unwrap();
    assert_eq!(outcome.accepted, 1);
    let run = h.run(id).await.unwrap();
    assert_eq!(run.summary.name.as_deref(), Some("cut\u{FFFD}"));
    let inputs = json(&run.inputs.unwrap().text);
    assert_eq!(inputs["text"], "a\u{0}b");
    assert_eq!(inputs["cut"], "x\u{FFFD}");
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn duplicate_creates_are_dropped_in_batches_and_conflict_alone() {
    let h = Harness::new().await;
    let id = RunId::new_v7();
    let start = now_minus(3);
    let post = json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": dotted_order(None, start, id), "start_time": rfc(start), "name": "dup",
    });
    let mut patch = post.clone();
    patch["end_time"] = json!(rfc(now_minus(1)));
    let body = || {
        let multipart = Multipart::new()
            .json(&format!("post.{id}"), &post)
            .json(&format!("patch.{id}"), &patch);
        let content_type = multipart.content_type();
        (content_type, gzip(&multipart.finish()))
    };
    for expected_duplicates in [0, 1] {
        let (content_type, raw) = body();
        let outcome = h
            .ingest
            .multipart(
                h.info(
                    "/langsmith/runs/multipart",
                    Some(&content_type),
                    Some("gzip"),
                ),
                chunked(&raw),
            )
            .await
            .unwrap();
        assert_eq!(outcome.duplicates, expected_duplicates);
        assert_eq!(outcome.accepted, 2 - expected_duplicates);
    }
    assert_eq!(h.run(id).await.unwrap().summary.event_count, 3);
    let metric_labels = orrery_core::metrics::IngestOperationLabels {
        protocol: orrery_blob::ArchiveProtocol::LangsmithRun.as_str(),
        result: "duplicate",
    };
    let metric_before = orrery_core::metrics::metrics()
        .ingest_operations
        .get_or_create(&metric_labels)
        .get();
    // POST /runs of a run created through a batch: 409.
    let result = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&post)),
        )
        .await;
    assert!(matches!(result, Err(IngestError::Conflict)), "{result:?}");

    let after_first_single = h.ingest.counters().duplicates;
    // A new run created twice with POST /runs.
    let other = RunId::new_v7();
    let create = json!({"id": other.to_string(), "start_time": rfc(start), "name": "single"});
    h.ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&create)),
        )
        .await
        .unwrap();
    let again = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&create)),
        )
        .await;
    assert!(matches!(again, Err(IngestError::Conflict)), "{again:?}");
    let after_second_single = h.ingest.counters().duplicates;
    h.drop().await;
    assert_eq!(
        after_first_single, 2,
        "the single-run conflict must count too"
    );
    assert_eq!(after_second_single, 3);
    assert!(
        orrery_core::metrics::metrics()
            .ingest_operations
            .get_or_create(&metric_labels)
            .get()
            >= metric_before + 2
    );
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn batched_operations_without_identity_take_it_from_the_same_request() {
    let h = Harness::new().await;
    let start = now_minus(30);
    let batch = |body: Value| {
        let h = &h;
        async move {
            h.ingest
                .batch(
                    h.info("/langsmith/runs/batch", Some("application/json"), None),
                    chunked(&bytes(&body)),
                )
                .await
                .unwrap()
        }
    };

    // An update without dotted_order whose create (with one) is in the
    // same request.
    let a = RunId::new_v7();
    let outcome = batch(json!({
        "post": [{
            "id": a.to_string(), "trace_id": a.to_string(), "name": "a",
            "dotted_order": dotted_order(None, start, a), "start_time": rfc(start),
            "session_name": "same-request",
        }],
        "patch": [{"id": a.to_string(), "outputs": {"done": true}, "end_time": rfc(now_minus(29))}],
    }))
    .await;
    assert_eq!((outcome.accepted, outcome.rejected), (2, 0));
    let stored = h.run(a).await.unwrap();
    assert_eq!(stored.summary.status, RunStatus::Success);
    assert_eq!(json(&stored.outputs.unwrap().text), json!({"done": true}));
    assert_eq!(
        stored.summary.project_id,
        h.project("same-request").await.unwrap()
    );

    // A root create without dotted_order, its update, and children that
    // name only their parent, listed before the parent and each other.
    let (root, child, grandchild) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let (child_start, grandchild_start) = (now_minus(28), now_minus(27));
    let outcome = batch(json!({
        "post": [
            {"id": grandchild.to_string(), "parent_run_id": child.to_string(),
             "name": "grandchild", "start_time": rfc(grandchild_start)},
            {"id": child.to_string(), "parent_run_id": root.to_string(), "name": "child",
             "start_time": rfc(child_start)},
            {"id": root.to_string(), "name": "root", "start_time": rfc(start)},
        ],
        "patch": [{"id": root.to_string(), "outputs": {"ok": 1}, "end_time": rfc(now_minus(26))}],
    }))
    .await;
    assert_eq!((outcome.accepted, outcome.rejected), (4, 0));
    let root_order = dotted_order(None, start, root);
    let child_order = dotted_order(Some(&root_order), child_start, child);
    let stored_root = h.run(root).await.unwrap();
    assert_eq!(stored_root.summary.status, RunStatus::Success);
    assert_eq!(
        stored_root.summary.dotted_order.as_deref(),
        Some(root_order.as_str())
    );
    let stored_child = h.run(child).await.unwrap();
    assert_eq!(stored_child.summary.trace_id.as_uuid(), root.as_uuid());
    assert_eq!(
        stored_child.summary.dotted_order.as_deref(),
        Some(child_order.as_str())
    );
    let stored_grandchild = h.run(grandchild).await.unwrap();
    assert_eq!(stored_grandchild.summary.trace_id.as_uuid(), root.as_uuid());
    assert_eq!(
        stored_grandchild.summary.dotted_order,
        Some(dotted_order(
            Some(&child_order),
            grandchild_start,
            grandchild
        ))
    );
    let trace =
        h.ch.storage
            .get_trace(
                &h.scope,
                orrery_core::ids::TraceId::from_uuid(root.as_uuid()),
            )
            .await
            .unwrap()
            .unwrap();
    assert_eq!(trace.runs.len(), 3);

    // Multipart: a create without dotted_order, its update and the
    // update's field part.
    let m = RunId::new_v7();
    let multipart = Multipart::new()
        .json(
            &format!("post.{m}"),
            &json!({"name": "m", "start_time": rfc(start)}),
        )
        .json(
            &format!("patch.{m}"),
            &json!({"end_time": rfc(now_minus(25))}),
        )
        .json(&format!("patch.{m}.outputs"), &json!({"answer": 42}));
    let content_type = multipart.content_type();
    let outcome = h
        .ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some(&content_type), None),
            chunked(&multipart.finish()),
        )
        .await
        .unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (2, 0));
    let stored = h.run(m).await.unwrap();
    assert_eq!(stored.summary.status, RunStatus::Success);
    assert_eq!(json(&stored.outputs.unwrap().text), json!({"answer": 42}));
    h.drop().await;
}

/// Whether the process can still create entries in `dir` (it always can
/// as root, whatever the permissions say).
#[cfg(unix)]
fn writable(dir: &std::path::Path) -> bool {
    let probe = dir.join("probe");
    let created = std::fs::create_dir(&probe).is_ok();
    let _ = std::fs::remove_dir(&probe);
    created
}

/// Sets the mode of `dir` and of every directory below it.
#[cfg(unix)]
fn set_tree_mode(dir: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            set_tree_mode(&path, mode);
        }
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_create_answered_409_after_a_failed_archive_write_is_archived() {
    let h = Harness::new().await;
    let archive_dir = h.dir.path().join("archive");
    std::fs::create_dir_all(&archive_dir).unwrap();
    let set_mode = |mode| set_tree_mode(&archive_dir, mode);
    set_mode(0o555);
    if writable(&archive_dir) {
        eprintln!("skipped: permissions do not stop this process from writing");
        set_mode(0o755);
        h.drop().await;
        return;
    }
    let id = RunId::new_v7();
    let create = json!({
        "id": id.to_string(), "name": "arch", "run_type": "chain",
        "start_time": rfc(now_minus(5)), "session_name": "archive-retry",
    });
    // The archive write fails, the trace store takes the create.
    let first = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&create)),
        )
        .await;
    assert!(
        matches!(first, Err(IngestError::Unavailable(_))),
        "{first:?}"
    );
    assert!(h.run(id).await.is_some());
    // The SDK's retry gets 409, which it takes as success: by then the
    // create is in the archive.
    set_mode(0o755);
    let retry = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&create)),
        )
        .await;
    assert!(matches!(retry, Err(IngestError::Conflict)), "{retry:?}");
    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let mut archived = Vec::new();
    for segment in &segments {
        archived.extend(h.blob.read_archive_segment(segment).await.unwrap());
    }
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].envelope.protocol, ArchiveProtocol::LangsmithRun);
    assert_eq!(
        json(std::str::from_utf8(&archived[0].body).unwrap()),
        create
    );
    // A 409 whose archive write fails is a retryable failure instead.
    set_mode(0o555);
    let again = h
        .ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            chunked(&bytes(&create)),
        )
        .await;
    assert!(
        matches!(again, Err(IngestError::Unavailable(_))),
        "{again:?}"
    );
    set_mode(0o755);
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn single_operations_complete_their_identity() {
    let h = Harness::new().await;
    let (parent, child, orphan) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
    let start = now_minus(20);
    let single = |body: &Value| chunked(&bytes(body));
    h.ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            single(&json!({
                "id": parent.to_string(), "name": "parent", "run_type": "chain",
                "start_time": rfc(start), "session_name": "manual", "inputs": {"a": 1},
            })),
        )
        .await
        .unwrap();
    let stored_parent = h.run(parent).await.unwrap();
    let parent_order = dotted_order(None, start, parent);
    assert_eq!(stored_parent.summary.trace_id.as_uuid(), parent.as_uuid());
    assert_eq!(
        stored_parent.summary.dotted_order.as_deref(),
        Some(parent_order.as_str())
    );

    // A manual child that names only its parent lands in its trace.
    let child_start = now_minus(19);
    h.ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            single(&json!({
                "id": child.to_string(), "parent_run_id": parent.to_string(), "name": "child",
                "run_type": "tool", "start_time": rfc(child_start), "session_name": "manual",
            })),
        )
        .await
        .unwrap();
    // An update without identity and project completes from the store.
    h.ingest
        .update_run(
            h.info(&format!("/langsmith/runs/{child}"), None, None),
            child,
            single(&json!({"end_time": rfc(now_minus(18)), "outputs": {"ok": true}})),
        )
        .await
        .unwrap();
    let stored_child = h.run(child).await.unwrap();
    assert_eq!(stored_child.summary.trace_id.as_uuid(), parent.as_uuid());
    assert_eq!(stored_child.summary.parent_run_id, Some(parent));
    assert_eq!(
        stored_child.summary.dotted_order,
        Some(dotted_order(Some(&parent_order), child_start, child))
    );
    assert_eq!(
        stored_child.summary.project_id,
        h.project("manual").await.unwrap()
    );
    assert_eq!(stored_child.summary.status, RunStatus::Success);
    assert_eq!(
        json(&stored_child.outputs.unwrap().text),
        json!({"ok": true})
    );

    // A child whose parent is unknown starts a trace of its own.
    h.ingest
        .create_run(
            h.info("/langsmith/runs", None, None),
            single(&json!({
                "id": orphan.to_string(), "parent_run_id": RunId::new_v7().to_string(),
                "start_time": rfc(start),
            })),
        )
        .await
        .unwrap();
    let stored_orphan = h.run(orphan).await.unwrap();
    assert_eq!(stored_orphan.summary.trace_id.as_uuid(), orphan.as_uuid());
    assert_eq!(stored_orphan.summary.dotted_order, None);

    let unknown = RunId::new_v7();
    let result = h
        .ingest
        .update_run(
            h.info("/langsmith/runs/x", None, None),
            unknown,
            single(&json!({"end_time": rfc(start)})),
        )
        .await;
    assert!(
        matches!(result, Err(IngestError::RunNotFound)),
        "{result:?}"
    );
    let invalid = [
        (
            json!({"id": RunId::new_v7().to_string(), "start_time": rfc(start), "session_id": ProjectId::new_v7().to_string()}),
            "unknown session",
        ),
        (
            json!({"id": RunId::new_v7().to_string(), "start_time": rfc(now_minus(500 * 86_400))}),
            "out of window",
        ),
        (
            json!({"id": RunId::new_v7().to_string(), "dotted_order": "nope"}),
            "dotted order",
        ),
        (json!({"id": RunId::new_v7().to_string()}), "no start time"),
    ];
    for (body, case) in invalid {
        let result = h
            .ingest
            .create_run(h.info("/langsmith/runs", None, None), single(&body))
            .await;
        let code = orrery_core::error::HasErrorCode::error_code(&result.unwrap_err());
        assert_eq!(code.http_status(), 422, "{case}");
    }
    h.drop().await;
}

/// Waits until `check` holds, for at most five seconds.
async fn eventually<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..100 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the condition did not hold in time");
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn updates_without_project_wait_for_their_create() {
    let h = Harness::new().await;
    let start = now_minus(30);
    let post = |id: RunId| {
        json!({
            "id": id.to_string(), "trace_id": id.to_string(),
            "dotted_order": dotted_order(None, start, id), "start_time": rfc(start),
            "name": "late", "session_name": "proj-x", "inputs": {"q": 1},
        })
    };
    // Python's update_run(..., trace_id=..., dotted_order=...): no project.
    let patch = |id: RunId| {
        json!({
            "id": id.to_string(), "trace_id": id.to_string(),
            "dotted_order": dotted_order(None, start, id), "end_time": rfc(now_minus(1)),
            "outputs": {"done": true}, "session_id": null, "session_name": null,
        })
    };
    let send = |posts: Vec<Value>, patches: Vec<Value>| {
        let body = json!({"post": posts, "patch": patches});
        h.ingest.batch(
            h.info("/langsmith/runs/batch", None, None),
            chunked(&bytes(&body)),
        )
    };
    let (same, separate, early, never) = (
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
        RunId::new_v7(),
    );
    send(vec![post(same)], vec![patch(same)]).await.unwrap();
    send(vec![post(separate)], vec![]).await.unwrap();
    send(vec![], vec![patch(separate)]).await.unwrap();
    let deferred = send(vec![], vec![patch(early)]).await.unwrap();
    assert_eq!(deferred.deferred, 1);
    assert_eq!(h.ingest.deferred_len(), 1);
    send(vec![post(early)], vec![]).await.unwrap();
    send(vec![], vec![patch(never)]).await.unwrap();

    let project = h.project("proj-x").await.unwrap();
    for id in [same, separate] {
        let run = h.run(id).await.unwrap();
        assert_eq!(run.summary.project_id, project);
        assert_eq!(run.summary.status, RunStatus::Success);
        assert!(run.inputs.is_some() && run.outputs.is_some());
    }
    eventually(|| async { h.run(early).await.is_some_and(|r| r.outputs.is_some()) }).await;
    let run = h.run(early).await.unwrap();
    assert_eq!(run.summary.project_id, project);
    assert_eq!(run.summary.status, RunStatus::Success);
    // One run, not a pending row in proj-x and a finished one elsewhere.
    let identities =
        h.ch.storage
            .run_identities(&h.scope, &[early])
            .await
            .unwrap();
    assert_eq!(identities.len(), 1);

    // An update whose run never appears goes to default at shutdown (or
    // after its window).
    assert!(h.run(never).await.is_none());
    let before = orrery_core::metrics::metrics()
        .ingest_unresolved_project
        .get();
    h.ingest.shutdown().await;
    let run = h.run(never).await.unwrap();
    assert_eq!(run.summary.project_id, h.project("default").await.unwrap());
    let counters = h.ingest.counters();
    assert_eq!(counters.deferred, 2);
    assert_eq!(counters.unresolved_project, 1);
    assert!(
        orrery_core::metrics::metrics()
            .ingest_unresolved_project
            .get()
            > before
    );
    assert!(orrery_core::metrics::encode().contains("orrery_ingest_unresolved_project_total"));
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn oversized_and_unreadable_bodies_fail_as_a_whole() {
    let mut config = IngestConfig::default();
    config.body.max_body_bytes = 4 * 1024;
    config.body.max_decoded_bytes = 64 * 1024;
    let h = Harness::with_config(config).await;
    let multipart = Multipart::new().part("x", "text/plain", &vec![b'a'; 8 * 1024]);
    let content_type = multipart.content_type();
    let body = multipart.finish();
    let info = |encoding| h.info("/langsmith/runs/multipart", Some(&content_type), encoding);
    let result = h.ingest.multipart(info(None), chunked(&body)).await;
    assert!(
        matches!(result, Err(IngestError::BodyTooLarge { .. })),
        "{result:?}"
    );
    let bomb = Multipart::new().part("x", "text/plain", &vec![b'a'; 1 << 20]);
    let bomb_type = bomb.content_type();
    let result = h
        .ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some(&bomb_type), Some("zstd")),
            chunked(&zstd(&bomb.finish())),
        )
        .await;
    assert!(
        matches!(result, Err(IngestError::DecodedTooLarge { .. })),
        "{result:?}"
    );
    let result = h
        .ingest
        .multipart(info(Some("zstd")), chunked(b"not zstd"))
        .await;
    assert!(
        matches!(result, Err(IngestError::Unreadable(_))),
        "{result:?}"
    );
    let result = h.ingest.multipart(info(Some("br")), chunked(&[])).await;
    assert!(
        matches!(result, Err(IngestError::UnsupportedEncoding)),
        "{result:?}"
    );
    let result = h
        .ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some("application/json"), None),
            chunked(&[]),
        )
        .await;
    assert!(matches!(result, Err(IngestError::Invalid(_))), "{result:?}");
    let result = h
        .ingest
        .batch(
            h.info("/langsmith/runs/batch", None, None),
            chunked(b"{\"post\": ["),
        )
        .await;
    assert!(
        matches!(result, Err(IngestError::Unreadable(_))),
        "{result:?}"
    );
    // Nothing of a failed request is archived.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        h.blob
            .list_archive_segments(h.scope.workspace_id())
            .await
            .unwrap()
            .is_empty()
    );
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_request_stops_waiting_for_its_writes_at_the_commit_deadline() {
    use orrery_blob::{ArchiveConfig, ArchiveWriter};
    use orrery_core::error::{ErrorCode, HasErrorCode as _};
    use orrery_storage::WriterConfig;
    use orrery_storage::testing::TestClickHouse;

    let ch = TestClickHouse::with_writer(WriterConfig::default()).await;
    let pg = orrery_meta::testing::TestDatabase::create().await;
    let tenant = pg.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let blob = orrery_blob::BlobStore::in_memory();
    // An archive whose group commit stays silent for far longer than the test.
    let archive = std::sync::Arc::new(ArchiveWriter::start(
        blob.clone(),
        ArchiveConfig {
            flush_interval: Duration::from_secs(600),
            ..ArchiveConfig::default()
        },
    ));
    let deadline = Duration::from_millis(200);
    let ingest = orrery_ingest::Ingest::start(
        orrery_ingest::IngestStores {
            storage: std::sync::Arc::new(ch.storage.clone()),
            meta: pg.meta.clone(),
            blob,
            archive: std::sync::Arc::clone(&archive),
        },
        IngestConfig {
            commit_deadline: deadline,
            ..IngestConfig::default()
        },
    );
    let create = json!({"post": [{
        "id": RunId::new_v7().to_string(),
        "start_time": rfc(now_minus(1)),
        "name": "silent",
    }]});
    let started = std::time::Instant::now();
    let error = ingest
        .batch(
            orrery_ingest::RequestInfo {
                scope,
                job_trace: None,
                path: "/langsmith/runs/batch",
                content_type: None,
                content_encoding: None,
                content_length: None,
            },
            chunked(&bytes(&create)),
        )
        .await
        .unwrap_err();
    assert!(started.elapsed() >= deadline, "{:?}", started.elapsed());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(error.error_code(), ErrorCode::Unavailable, "{error}");
    ingest.shutdown().await;
    archive.shutdown().await;
    ch.drop().await;
    pg.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn single_operations_do_not_wait_for_the_group_commits() {
    use orrery_blob::{ArchiveConfig, ArchiveWriter};
    use orrery_storage::WriterConfig;
    use orrery_storage::testing::TestClickHouse;

    // Group commits that would hold a batch for a minute.
    let slow = Duration::from_secs(60);
    let ch = TestClickHouse::with_writer(WriterConfig {
        flush_interval: slow,
        ..WriterConfig::default()
    })
    .await;
    let pg = orrery_meta::testing::TestDatabase::create().await;
    let tenant = pg.meta.ensure_local_tenant().await.unwrap();
    #[allow(clippy::disallowed_methods)]
    let scope = tenant.workspace.scope();
    let blob = orrery_blob::BlobStore::in_memory();
    let archive = std::sync::Arc::new(ArchiveWriter::start(
        blob.clone(),
        ArchiveConfig {
            flush_interval: slow,
            ..ArchiveConfig::default()
        },
    ));
    let ingest = orrery_ingest::Ingest::start(
        orrery_ingest::IngestStores {
            storage: std::sync::Arc::new(ch.storage.clone()),
            meta: pg.meta.clone(),
            blob,
            archive: std::sync::Arc::clone(&archive),
        },
        IngestConfig::default(),
    );
    let info = |path| orrery_ingest::RequestInfo {
        scope,
        job_trace: None,
        path,
        content_type: None,
        content_encoding: None,
        content_length: None,
    };
    let id = RunId::new_v7();
    let started = std::time::Instant::now();
    let create = json!({"id": id.to_string(), "start_time": rfc(now_minus(1)), "name": "fast"});
    ingest
        .create_run(info("/langsmith/runs"), chunked(&bytes(&create)))
        .await
        .unwrap();
    ingest
        .update_run(
            info("/langsmith/runs/x"),
            id,
            chunked(&bytes(&json!({"end_time": rfc(now_minus(0))}))),
        )
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    let run = ch.storage.get_run(&scope, id, None).await.unwrap().unwrap();
    assert_eq!(run.summary.status, RunStatus::Success);
    ingest.shutdown().await;
    archive.shutdown().await;
    ch.drop().await;
    pg.drop().await;
}

/// A batch of `n` empty operations: 3 bytes each.
fn empty_operations(n: usize) -> Vec<u8> {
    let mut body = b"{\"post\":[".to_vec();
    for i in 0..n {
        if i > 0 {
            body.push(b',');
        }
        body.extend_from_slice(b"{}");
    }
    body.extend_from_slice(b"]}");
    body
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn operations_are_capped_and_charged_before_they_are_decoded() {
    // The default limits: 5,000,000 empty operations (15 MB, a few kB
    // gzipped) would take gigabytes once decoded and placed.
    let h = Harness::new().await;
    let compressed = gzip(&empty_operations(5_000_000));
    assert!(compressed.len() < 100_000);
    let result = h
        .ingest
        .batch(
            h.info(
                "/langsmith/runs/batch",
                Some("application/json"),
                Some("gzip"),
            ),
            chunked(&compressed),
        )
        .await;
    assert!(
        matches!(
            result,
            Err(IngestError::TooManyOperations { limit: 100_000 })
        ),
        "{result:?}"
    );
    h.drop().await;

    // A small budget: what operations take in memory is charged, not
    // only their bytes (5,000 operations of 3 bytes need about 15 MiB).
    let h = Harness::with_config(IngestConfig {
        buffer_bytes: 8 << 20,
        max_operations: 1_000_000,
        ..IngestConfig::default()
    })
    .await;
    let batch = |n| {
        let h = &h;
        async move {
            h.ingest
                .batch(
                    h.info("/langsmith/runs/batch", Some("application/json"), None),
                    chunked(&empty_operations(n)),
                )
                .await
        }
    };
    let result = batch(5_000).await;
    assert!(
        matches!(result, Err(IngestError::ExpandsTooMuch { .. })),
        "{result:?}"
    );
    // A batch that fits is ingested, and its reservation is released.
    let outcome = batch(1_000).await.unwrap();
    assert_eq!((outcome.accepted, outcome.rejected), (0, 1_000));
    assert_eq!(
        h.ingest.counters().rejected(RejectReason::InvalidField),
        1_000
    );
    h.drop().await;

    // Multipart: operations and parts are capped as they stream.
    let h = Harness::with_config(IngestConfig {
        max_operations: 10,
        ..IngestConfig::default()
    })
    .await;
    let send = |multipart: Multipart| {
        let h = &h;
        async move {
            let content_type = multipart.content_type();
            h.ingest
                .multipart(
                    h.info("/langsmith/runs/multipart", Some(&content_type), None),
                    chunked(&multipart.finish()),
                )
                .await
        }
    };
    let mut operations = Multipart::new();
    for _ in 0..11 {
        operations = operations.json(&format!("post.{}", RunId::new_v7()), &json!({}));
    }
    let result = send(operations).await;
    assert!(
        matches!(result, Err(IngestError::TooManyOperations { limit: 10 })),
        "{result:?}"
    );
    let mut parts = Multipart::new();
    for _ in 0..81 {
        parts = parts.part("junk", "text/plain", b"x");
    }
    let result = send(parts).await;
    assert!(
        matches!(result, Err(IngestError::TooManyParts { limit: 80 })),
        "{result:?}"
    );
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_requests_larger_than_the_budget_still_make_progress() {
    // Eight compressed batches of 10 MiB decoded each (five copies of their
    // text, about 50 MiB reserved each) against a budget of 160 MiB: three
    // fit at once.
    let buffer_wait = Duration::from_secs(10);
    let h = Harness::with_config(IngestConfig {
        buffer_bytes: 160 << 20,
        buffer_wait,
        ..IngestConfig::default()
    })
    .await;
    let start = now_minus(5);
    let bodies: Vec<Vec<u8>> = (0..8)
        .map(|_| {
            let id = RunId::new_v7();
            let body = json!({"post": [{
                "id": id.to_string(), "trace_id": id.to_string(),
                "dotted_order": dotted_order(None, start, id), "start_time": rfc(start),
                "inputs": {"text": "x".repeat(10 << 20)},
            }]});
            zstd(&bytes(&body))
        })
        .collect();
    let started = std::time::Instant::now();
    let results = futures_util::future::join_all(bodies.iter().map(|body| {
        h.ingest.batch(
            h.info(
                "/langsmith/runs/batch",
                Some("application/json"),
                Some("zstd"),
            ),
            chunked(body),
        )
    }))
    .await;
    let accepted = results.iter().filter(|r| r.is_ok()).count();
    let overloaded = results
        .iter()
        .filter(|r| matches!(r, Err(IngestError::Overloaded)))
        .count();
    assert_eq!(accepted + overloaded, 8, "{results:?}");
    assert!(accepted >= 3, "{accepted} accepted");
    // Nobody waited the whole wait for the others. Before the fix they
    // starved each other for longer than the wait; a fixed bound of a few
    // seconds failed on slower CI runners.
    assert!(started.elapsed() < buffer_wait, "{:?}", started.elapsed());
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn batched_feedback_is_filed_checked_against_configs_and_replayed_alike() {
    let h = Harness::new().await;
    let pass_fail = orrery_core::feedback_config::FeedbackConfig::from_json(&json!({
        "type": "categorical",
        "categories": [{"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}],
    }))
    .unwrap();
    h.pg.meta
        .feedback_configs()
        .put(&h.scope, "verdict", &pass_fail, false)
        .await
        .unwrap();
    let run = RunId::new_v7();
    let start = now_minus(5);
    let order = dotted_order(None, start, run);
    let ids: Vec<FeedbackId> = (0..6).map(|_| FeedbackId::new_v7()).collect();
    let unknown_run = RunId::new_v7();
    let entries = [
        // On the request's own run: filed under its identity.
        json!({"run_id": run.to_string(), "trace_id": run.to_string(), "key": "verdict",
               "score": 1, "value": "Pass"}),
        // Not a category of the key's config: refused.
        json!({"run_id": run.to_string(), "trace_id": run.to_string(), "key": "verdict",
               "score": 0.5}),
        // The first config of a key becomes the key's.
        json!({"run_id": run.to_string(), "trace_id": run.to_string(), "key": "accuracy",
               "score": 0.5, "feedback_config": {"type": "continuous", "min": 0, "max": 1}}),
        // Checked against the config the entry before stored: refused.
        json!({"run_id": run.to_string(), "trace_id": run.to_string(), "key": "accuracy",
               "score": 2}),
        // A run not stored, naming a project that does not exist: kept,
        // unfiled.
        json!({"run_id": unknown_run.to_string(), "trace_id": unknown_run.to_string(),
               "key": "verdict", "score": 0, "session_id": ProjectId::new_v7().to_string()}),
        // About a project that does not exist: refused, and its config is
        // not stored.
        json!({"key": "never", "score": 1, "session_id": ProjectId::new_v7().to_string(),
               "feedback_config": {"type": "freeform"}}),
    ];
    let mut body = Multipart::new().json(
        &format!("post.{run}"),
        &json!({"id": run.to_string(), "trace_id": run.to_string(), "dotted_order": order,
                "name": "judged", "run_type": "chain", "start_time": rfc(start),
                "session_name": "feedback-checks"}),
    );
    for (id, entry) in ids.iter().zip(&entries) {
        body = body.json(&format!("feedback.{id}"), entry);
    }
    let content_type = body.content_type();
    let raw = body.finish();
    let outcome = h
        .ingest
        .multipart(
            h.info("/langsmith/runs/multipart", Some(&content_type), None),
            chunked(&raw),
        )
        .await
        .unwrap();
    assert_eq!(
        (outcome.accepted, outcome.rejected, outcome.feedback),
        (1, 3, 3)
    );
    let snapshot = h.ingest.counters();
    assert_eq!(snapshot.rejected(RejectReason::InvalidFeedback), 3);

    let project = h.project("feedback-checks").await.unwrap();
    let stored = |id: FeedbackId| {
        let storage = h.ch.storage.clone();
        let scope = h.scope;
        async move { storage.get_feedback(&scope, id).await.unwrap() }
    };
    let filed = stored(ids[0]).await.unwrap();
    assert_eq!(filed.project_id, Some(project));
    assert_eq!(
        filed.run_start_time.map(|t| t.as_micros() / 1_000),
        Some(start.as_micros() / 1_000)
    );
    assert!(stored(ids[1]).await.is_none());
    assert!(stored(ids[2]).await.is_some());
    assert!(stored(ids[3]).await.is_none());
    let unfiled = stored(ids[4]).await.unwrap();
    assert_eq!((unfiled.project_id, unfiled.run_start_time), (None, None));
    let accuracy =
        h.pg.meta
            .feedback_configs()
            .get_many(&h.scope, &["accuracy".to_owned()])
            .await
            .unwrap();
    assert_eq!(accuracy.len(), 1, "the first config of a key is stored");
    assert!(
        h.pg.meta
            .feedback_configs()
            .get_many(&h.scope, &["never".to_owned()])
            .await
            .unwrap()
            .is_empty(),
        "a refused entry stores no config"
    );
    assert!(stored(ids[5]).await.is_none());

    let segments = h
        .blob
        .list_archive_segments(h.scope.workspace_id())
        .await
        .unwrap();
    let mut records = Vec::new();
    for segment in &segments {
        records.extend(h.blob.read_archive_segment(segment).await.unwrap());
    }
    let record = records
        .iter()
        .find(|r| r.envelope.protocol == ArchiveProtocol::LangsmithMultipart)
        .unwrap();
    assert_eq!(record.envelope.rejected_feedback, [1, 3, 5]);
    assert_eq!(record.envelope.seq_count, 7);
    assert!(record.envelope.feedback_materialized);
    assert_eq!(
        records
            .iter()
            .filter(|r| r.envelope.protocol == ArchiveProtocol::OrreryFeedback)
            .count(),
        3
    );

    // A replay refuses the same entries, even with the configs changed
    // since, and writes the same rows.
    h.pg.meta
        .feedback_configs()
        .delete(&h.scope, "verdict")
        .await
        .unwrap();
    let fresh = orrery_storage::testing::TestClickHouse::create().await;
    let second = orrery_ingest::Ingest::start(
        orrery_ingest::IngestStores {
            storage: std::sync::Arc::new(fresh.storage.clone()),
            meta: h.pg.meta.clone(),
            blob: h.blob.clone(),
            archive: std::sync::Arc::clone(&h.archive),
        },
        IngestConfig::default(),
    );
    let report = second
        .replay_workspace(h.scope.workspace_id(), orrery_ingest::ReplayMode::InPlace)
        .await
        .unwrap();
    assert_eq!(report.written, 4, "{report:?}");
    for id in &ids {
        let original = stored(*id).await;
        let replayed = fresh.storage.get_feedback(&h.scope, *id).await.unwrap();
        assert_eq!(
            replayed
                .as_ref()
                .map(|f| (f.version, f.created_at, f.project_id, f.score)),
            original
                .as_ref()
                .map(|f| (f.version, f.created_at, f.project_id, f.score)),
            "{id}"
        );
    }
    second.shutdown().await;
    fresh.drop().await;
    h.drop().await;
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim021_evicted_duplicate_only_increments_event_count() {
    for capacity in [32, 64] {
        let h = Harness::with_config(IngestConfig {
            identity_cache_runs: capacity,
            ..IngestConfig::default()
        })
        .await;
        let start = now_minus(3);
        let make = |id: RunId| {
            json!({
                "id": id.to_string(), "trace_id": id.to_string(),
                "dotted_order": dotted_order(None, start, id), "start_time": rfc(start), "name": "retained",
                "inputs": {"q": "unchanged"}
            })
        };
        // Balanced deterministic UUID suffixes exercise every cache shard.
        let base = uuid::Uuid::now_v7().as_u128() & !0xffff;
        let next = |i: usize| RunId::from_uuid(uuid::Uuid::from_u128(base + i as u128));
        let id = next(0);
        let original = make(id);
        let send = |posts: Vec<Value>| {
            h.ingest.batch(
                h.info("/langsmith/runs/batch", None, None),
                chunked(&bytes(&json!({"post": posts}))),
            )
        };
        send(vec![original.clone()]).await.unwrap();
        send((1..capacity).map(|i| make(next(i))).collect())
            .await
            .unwrap();
        let duplicate = send(vec![original.clone()]).await.unwrap();
        assert_eq!(duplicate.duplicates, 1);
        assert_eq!(h.run(id).await.unwrap().summary.event_count, 1);
        // Populate a complete newer cache generation, then resend the old identity.
        send((capacity..2 * capacity).map(|i| make(next(i))).collect())
            .await
            .unwrap();
        let before = h.run(id).await.unwrap();
        let duplicate = send(vec![original]).await.unwrap();
        assert_eq!(duplicate.duplicates, 0);
        assert_eq!(duplicate.accepted, 1);
        let after = h.run(id).await.unwrap();
        assert_eq!(after.summary.event_count, 2);
        assert_eq!(after.summary.id, before.summary.id);
        assert_eq!(after.summary.project_id, before.summary.project_id);
        assert_eq!(after.summary.name, before.summary.name);
        assert_eq!(after.inputs, before.inputs);
        assert_eq!(
            h.ch.storage
                .run_identities(&h.scope, &[id])
                .await
                .unwrap()
                .len(),
            1
        );
        h.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers and 60-second deferral: just security limits"]
async fn lim022_elapsed_deferral_window_default_and_lowered_resolution() {
    use orrery_ingest::{Ingest, IngestStores};
    use std::sync::Arc;
    for interval in [Duration::from_millis(250), Duration::from_millis(50)] {
        let h = Harness::new().await;
        let ingest = Ingest::start(
            IngestStores {
                storage: Arc::new(h.ch.storage.clone()),
                meta: h.pg.meta.clone(),
                blob: h.blob.clone(),
                archive: Arc::clone(&h.archive),
            },
            IngestConfig {
                deferred_interval: interval,
                ..IngestConfig::default()
            },
        );
        let id = RunId::new_v7();
        let start = now_minus(3);
        let patch = json!({"id": id.to_string(), "trace_id": id.to_string(),
            "dotted_order": dotted_order(None, start, id), "end_time": rfc(now_minus(1)), "outputs": {"done": true}});
        let began = std::time::Instant::now();
        let result = ingest
            .batch(
                h.info("/langsmith/runs/batch", None, None),
                chunked(&bytes(&json!({"patch": [patch]}))),
            )
            .await
            .unwrap();
        assert_eq!(result.deferred, 1);
        tokio::time::sleep(Duration::from_secs(59).saturating_sub(began.elapsed())).await;
        assert!(
            h.run(id).await.is_none(),
            "deferred event persisted before its window"
        );
        loop {
            if let Some(run) = h.run(id).await {
                assert!(began.elapsed() >= Duration::from_secs(60));
                assert_eq!(run.summary.project_id, h.project("default").await.unwrap());
                assert_eq!(run.summary.event_count, 1);
                assert!(run.outputs.is_some());
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(63));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(ingest.counters().unresolved_project, 1);
        ingest.shutdown().await;
        h.drop().await;
    }
}
