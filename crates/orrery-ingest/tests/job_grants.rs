//! Job grants must authorize the identity resolved from the cache or storage.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]
mod common;

use common::{Harness, chunked};
use orrery_core::{
    ids::{ExampleId, ProjectId, RunId, TraceId},
    job::{ProjectGrant, TraceGrant},
    time::Timestamp,
};
use orrery_ingest::{Ingest, IngestConfig, IngestError, IngestStores, testing::Multipart};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn resolved_trace_grants_are_enforced_for_every_transport() {
    let h = Harness::new().await;
    let mut violations = Vec::new();
    for cached in [true, false] {
        for transport in ["single", "batch", "multipart"] {
            let victim = RunId::new_v7();
            let original = json!({"id":victim,"name":"victim","run_type":"chain",
                "start_time":Timestamp::now(),"session_name":"victims","outputs":{"safe":true}});
            h.ingest
                .create_run(
                    h.info("/runs", None, None),
                    chunked(&serde_json::to_vec(&original).unwrap()),
                )
                .await
                .unwrap();
            let fresh = (!cached).then(|| {
                Ingest::start(
                    IngestStores {
                        storage: Arc::new(h.ch.storage.clone()),
                        meta: h.pg.meta.clone(),
                        blob: h.blob.clone(),
                        archive: Arc::clone(&h.archive),
                    },
                    IngestConfig::default(),
                )
            });
            let ingest = fresh.as_ref().unwrap_or(&h.ingest);
            let grant = TraceGrant {
                trace_id: TraceId::new_v7(),
                project: ProjectGrant::Name("victims".to_owned()),
                reference_example_id: None,
            };
            // The supplied grant is legitimate, but the run id resolves to
            // another trace when dotted_order is absent.
            let patch = json!({"id":victim,"trace_id":grant.trace_id,
                "session_name":"victims","outputs":{"safe":false}});
            let allowed_id = RunId::from_uuid(grant.trace_id.as_uuid());
            let allowed = json!({"id":allowed_id,"trace_id":grant.trace_id,
                "session_name":"victims","name":"allowed","run_type":"chain",
                "start_time":Timestamp::now()});
            let before = h
                .blob
                .list_archive_segments(h.scope.workspace_id())
                .await
                .unwrap();
            let mut info = h.info("/runs", None, None);
            info.job_trace = Some(&grant);
            let result = match transport {
                "single" => {
                    ingest
                        .update_run(info, victim, chunked(&serde_json::to_vec(&patch).unwrap()))
                        .await
                }
                "batch" => ingest
                    .batch(
                        info,
                        chunked(
                            &serde_json::to_vec(&json!({"post":[allowed],"patch":[patch]}))
                                .unwrap(),
                        ),
                    )
                    .await
                    .map(|_| ()),
                _ => {
                    let multipart = Multipart::new()
                        .json(&format!("post.{allowed_id}"), &allowed)
                        .json(&format!("patch.{victim}"), &patch);
                    let content_type = multipart.content_type();
                    info.content_type = Some(&content_type);
                    ingest
                        .multipart(info, chunked(&multipart.finish()))
                        .await
                        .map(|_| ())
                }
            };
            let after = h
                .blob
                .list_archive_segments(h.scope.workspace_id())
                .await
                .unwrap();
            let stored = h.run(victim).await.unwrap();
            let safe = stored.outputs.as_ref().is_some_and(|p| {
                serde_json::from_str::<serde_json::Value>(&p.text).unwrap() == json!({"safe":true})
            });
            let atomic = h.run(allowed_id).await.is_none();
            if !matches!(result, Err(IngestError::Forbidden(_)))
                || before != after
                || !safe
                || !atomic
            {
                violations.push((
                    cached,
                    transport,
                    result.map(|()| "accepted"),
                    before == after,
                    safe,
                    atomic,
                ));
            }
            if let Some(fresh) = fresh {
                fresh.shutdown().await;
            }
        }
    }
    h.drop().await;
    assert!(violations.is_empty(), "forbidden writes: {violations:?}");
}

async fn write(h: &Harness, grant: &TraceGrant, run: serde_json::Value) -> Result<(), IngestError> {
    let mut info = h.info("/runs", None, None);
    info.job_trace = Some(grant);
    h.ingest
        .create_run(info, chunked(&serde_json::to_vec(&run).unwrap()))
        .await
}

fn run(id: RunId, extra: &serde_json::Value) -> serde_json::Value {
    let mut run = json!({"id": id, "session_name": "work", "name": "n",
        "run_type": "chain", "start_time": Timestamp::now()});
    let fields = run.as_object_mut().unwrap();
    for (key, value) in extra.as_object().unwrap() {
        fields.insert(key.clone(), value.clone());
    }
    run
}

fn grant(project: ProjectGrant, example: Option<ExampleId>) -> (TraceGrant, RunId) {
    let trace = TraceId::new_v7();
    let root = RunId::from_uuid(trace.as_uuid());
    let grant = TraceGrant {
        trace_id: trace,
        project,
        reference_example_id: example,
    };
    (grant, root)
}

fn refused(result: &Result<(), IngestError>, expected: &str) -> bool {
    matches!(result, Err(IngestError::Forbidden(message)) if *message == expected)
}

const OTHER_TRACE: &str = "a run of another trace";
const OTHER_PROJECT: &str = "a run that does not name the job's project";
const OTHER_EXAMPLE: &str = "a run that names another reference example";

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_writes_only_its_own_trace_project_and_example() {
    let h = Harness::new().await;
    let work = || ProjectGrant::Name("work".to_owned());

    // Its root, with and without the trace id, is its own.
    let (g, root) = grant(work(), None);
    write(&h, &g, run(root, &json!({"trace_id": g.trace_id})))
        .await
        .unwrap();
    let (g, root) = grant(work(), None);
    write(&h, &g, run(root, &json!({}))).await.unwrap();

    let (g, root) = grant(work(), None);
    let result = write(
        &h,
        &g,
        run(RunId::new_v7(), &json!({"trace_id": TraceId::new_v7()})),
    )
    .await;
    assert!(refused(&result, OTHER_TRACE), "{result:?}");
    let result = write(&h, &g, run(RunId::new_v7(), &json!({}))).await;
    assert!(refused(&result, OTHER_TRACE), "{result:?}");
    let result = write(
        &h,
        &g,
        run(root, &json!({"parent_run_id": RunId::new_v7()})),
    )
    .await;
    assert!(refused(&result, OTHER_TRACE), "{result:?}");

    let extra = json!({"trace_id": g.trace_id, "session_name": "other"});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(refused(&result, OTHER_PROJECT), "{result:?}");
    // A session id wins over the name, even when the name is the job's.
    let extra = json!({"trace_id": g.trace_id, "session_id": ProjectId::new_v7()});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(refused(&result, OTHER_PROJECT), "{result:?}");

    let extra = json!({"trace_id": g.trace_id, "reference_example_id": ExampleId::new_v7()});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(refused(&result, OTHER_EXAMPLE), "{result:?}");
    let example = ExampleId::new_v7();
    let (g, root) = grant(work(), Some(example));
    let extra = json!({"trace_id": g.trace_id, "reference_example_id": example});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(
        !matches!(result, Err(IngestError::Forbidden(_))),
        "{result:?}"
    );

    // A project granted by id must be named by that id.
    let project = ProjectId::new_v7();
    let (g, root) = grant(ProjectGrant::Id(project), None);
    let extra = json!({"trace_id": g.trace_id, "session_id": project});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(
        !matches!(result, Err(IngestError::Forbidden(_))),
        "{result:?}"
    );
    let extra = json!({"trace_id": g.trace_id, "session_id": ProjectId::new_v7()});
    let result = write(&h, &g, run(root, &extra)).await;
    assert!(refused(&result, OTHER_PROJECT), "{result:?}");
    h.drop().await;
}

/// CWE-863 (red-team RT-02): a job key may write no attachment, and its
/// request is refused before one is stored, whatever trace the run names.
/// It was refused only after the whole body was read, which left every
/// attachment it carried in the job's workspace's blob store.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_job_stores_no_attachment_of_a_refused_request() {
    let h = Harness::new().await;
    let (g, root) = grant(ProjectGrant::Name("work".to_owned()), None);
    let other = RunId::new_v7();
    for (id, body) in [
        (root, run(root, &json!({"trace_id": g.trace_id}))),
        (other, run(other, &json!({}))),
    ] {
        let multipart = Multipart::new().json(&format!("post.{id}"), &body).part(
            &format!("attachment.{id}.notes"),
            "text/plain",
            b"hi",
        );
        let content_type = multipart.content_type();
        let mut info = h.info("/runs/multipart", Some(&content_type), None);
        info.job_trace = Some(&g);
        let result = h
            .ingest
            .multipart(info, chunked(&multipart.finish()))
            .await
            .map(|_| ());
        assert!(refused(&result, "attachments"), "{result:?}");
    }
    let attachments = h.dir.path().join("attachments");
    assert!(
        !attachments.exists() || std::fs::read_dir(&attachments).unwrap().next().is_none(),
        "a refused request stored an attachment"
    );
    h.drop().await;
}
