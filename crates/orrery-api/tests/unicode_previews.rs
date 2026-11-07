//! Unicode scalar previews and byte-limited offload previews through HTTP.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn unicode_previews_agree_in_rust_clickhouse_and_http() {
    let f = Fixture::new().await;
    let router = f.router();
    for text in [
        "😀".repeat(2050),
        "a\u{301}".repeat(1050),
        "👩\u{200d}💻".repeat(800),
        "\"\\\n".repeat(1200),
        "😀a\u{301}👩\u{200d}💻".repeat(10000),
    ] {
        let id = RunId::new_v7();
        let payload = json!({"text": text});
        let mut run = root_run(id, ago(5), "unicode", "unicode", "chain");
        run["inputs"] = payload.clone();
        run["outputs"] = payload.clone();
        run["error"] = json!(text);
        run["extra"] = json!({"metadata": {"thread_id": id.to_string()}});
        f.ingest_batch(&router, &json!({"post": [run]})).await;
        let stored =
            f.ch.storage
                .get_run(&f.scope, id, None)
                .await
                .unwrap()
                .unwrap();
        let thread =
            f.ch.storage
                .get_thread(
                    &f.scope,
                    stored.summary.project_id,
                    &id.to_string(),
                    &orrery_core::thread::ThreadTurnsQuery::default(),
                    orrery_core::time::Timestamp::now(),
                )
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            thread.thread.first_inputs_preview,
            stored.summary.inputs_preview
        );
        assert_eq!(
            thread.thread.last_outputs_preview,
            stored.summary.outputs_preview
        );
        let query = json!({"project_ids": [stored.summary.project_id], "time_range": {"from": ago(60), "to": ago(-60)}, "filter": {"op": "eq", "field": "id", "value": id}});
        let listed = send(
            &router,
            request(
                Method::POST,
                "/api/v1/runs/query",
                Some(&f.key),
                Some(&query),
            ),
        )
        .await;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
        for (field, value, stored_payload, preview) in [
            (
                "inputs",
                payload.clone(),
                stored.inputs.as_ref().unwrap(),
                stored.summary.inputs_preview.as_ref().unwrap(),
            ),
            (
                "outputs",
                payload,
                stored.outputs.as_ref().unwrap(),
                stored.summary.outputs_preview.as_ref().unwrap(),
            ),
            (
                "error",
                json!(text),
                stored.error.as_ref().unwrap(),
                stored.summary.error_preview.as_ref().unwrap(),
            ),
        ] {
            let full = serde_json::to_string(&value).unwrap();
            let expected: String = full.chars().take(2048).collect();
            assert_eq!(expected.chars().count(), 2048);
            assert_eq!(*preview, expected);
            assert_eq!(
                listed.body["items"][0][format!("{field}_preview")],
                expected
            );
            assert_eq!(stored_payload.pointer.is_some(), full.len() > 65536);
            if stored_payload.pointer.is_some() {
                assert!(stored_payload.text.len() <= 8192);
                assert!(full.starts_with(&stored_payload.text));
                let next = full
                    .get(stored_payload.text.len()..)
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                assert!(stored_payload.text.len() + next.len_utf8() > 8192);
            }
            let read = send(
                &router,
                request(
                    Method::GET,
                    &format!("/api/v1/runs/{id}/payloads/{field}"),
                    Some(&f.key),
                    None,
                ),
            )
            .await;
            assert_eq!(read.status, StatusCode::OK);
            assert_eq!(read.body, value);
        }
    }
    f.drop().await;
}
