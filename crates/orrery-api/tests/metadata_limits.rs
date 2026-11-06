//! Metadata index byte boundaries and full extra fidelity.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn metadata_filters_use_truncated_utf8_while_extra_stays_exact() {
    let f = Fixture::new().await;
    let router = f.router();
    let metadata = json!({
        "a": "a".repeat(1023), "b": "b".repeat(1024), "c": "c".repeat(1025),
        "emoji_fit": format!("{}😀", "x".repeat(1020)),
        "emoji_cut": format!("{}😀", "x".repeat(1021)),
        "combining": format!("{}a\u{301}", "x".repeat(1023)),
        "object": {"s": "x".repeat(1024)}
    });
    let extra = json!({"metadata": metadata, "padding": "z".repeat(70000)});
    let id = RunId::new_v7();
    let mut run = root_run(id, ago(5), "metadata", "metadata", "chain");
    run["extra"] = extra.clone();
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let stored =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    let index = &stored.summary.metadata;
    assert_eq!(index["a"], "a".repeat(1023));
    assert_eq!(index["b"], "b".repeat(1024));
    assert_eq!(index["c"], "c".repeat(1024));
    assert_eq!(index["emoji_fit"], format!("{}😀", "x".repeat(1020)));
    assert_eq!(index["emoji_cut"], "x".repeat(1021));
    assert_eq!(index["combining"], format!("{}a", "x".repeat(1023)));
    assert_eq!(index["object"].len(), 1024);
    assert!(serde_json::from_str::<serde_json::Value>(&index["object"]).is_err());
    assert!(stored.extra.unwrap().pointer.is_some());
    let full = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/runs/{id}/payloads/extra"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(full.body, extra);
    for (value, expected) in [("c".repeat(1024), 1), ("c".repeat(1025), 0)] {
        let query = json!({"project_ids": [stored.summary.project_id], "time_range": {"from": ago(60), "to": ago(-60)}, "filter": {"op": "metadata", "key": "c", "value": value}});
        let answer = send(
            &router,
            request(
                Method::POST,
                "/api/v1/runs/query",
                Some(&f.key),
                Some(&query),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.body["items"].as_array().unwrap().len(), expected);
    }
    f.drop().await;
}
