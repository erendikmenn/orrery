//! Job grants must authorize the identity resolved from the cache or storage.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]
mod common;

use common::{Harness, chunked};
use orrery_core::{
    ids::{RunId, TraceId},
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
