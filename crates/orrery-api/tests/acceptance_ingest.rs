//! B-2 ingest integration assertions, using independent literal expected values.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use orrery_core::ids::RunId;
use orrery_ingest::testing::Multipart;
use orrery_storage::Storage as _;
use serde_json::{Value, json};
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_multipart_post_precedes_patch_in_either_wire_order() {
    let f = Fixture::new().await;
    let app = f.router();
    for patch_first in [false, true] {
        let id = RunId::new_v7();
        let mut post = root_run(id, ago(5), "order", "original", "chain");
        post["outputs"] = json!({"old": true});
        // Identity must come from this request's post even when it comes later.
        let patch = json!({"id": id, "outputs": {"new": true}, "name": "patched"});
        let parts = if patch_first {
            Multipart::new()
                .json(&format!("patch.{id}"), &patch)
                .json(&format!("post.{id}"), &post)
        } else {
            Multipart::new()
                .json(&format!("post.{id}"), &post)
                .json(&format!("patch.{id}"), &patch)
        };
        let answer = send(
            &app,
            Request::post("/langsmith/runs/multipart")
                .header("x-api-key", &f.key)
                .header("content-type", parts.content_type())
                .body(Body::from(parts.finish()))
                .unwrap(),
        )
        .await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
        let stored =
            f.ch.storage
                .get_run(&f.scope, id, None)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.summary.name.as_deref(), Some("patched"));
        assert_eq!(
            serde_json::from_str::<Value>(&stored.outputs.unwrap().text).unwrap(),
            json!({"new": true})
        );
        assert_eq!(stored.summary.event_count, 2);
        assert_eq!(stored.summary.trace_id.to_string(), id.to_string());
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_objects_and_arrays_replace_whole_values() {
    let f = Fixture::new().await;
    let app = f.router();
    let id = RunId::new_v7();
    let mut post = root_run(id, ago(5), "replace", "original", "chain");
    post["outputs"] = json!({"nested": {"old": 1, "keep": 2}, "old": true});
    post["extra"] = json!({"metadata": {"old": "discard", "shared": "old"}, "old": true});
    post["tags"] = json!(["old", "shared"]);
    post["events"] = json!([{"name": "old"}]);
    f.ingest_batch(&app, &json!({"post": [post]})).await;
    let patch = json!({"id": id,
        "outputs": {"nested": {"new": 3}},
        "extra": {"metadata": {"shared": "new"}, "replacement": true},
        "tags": ["new"], "events": [{"name": "new"}]});
    f.ingest_batch(&app, &json!({"patch": [patch.clone()]}))
        .await;
    let stored =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    for (field, payload) in [
        ("outputs", stored.outputs),
        ("extra", stored.extra),
        ("events", stored.events),
    ] {
        assert_eq!(
            serde_json::from_str::<Value>(&payload.unwrap().text).unwrap(),
            patch[field]
        );
    }
    assert_eq!(stored.summary.tags, ["new"]);
    assert_eq!(stored.summary.metadata.len(), 1);
    assert_eq!(stored.summary.metadata["shared"], "new");
    // Explicit empty values clear collections; old members must not survive.
    f.ingest_batch(&app, &json!({"patch": [{"id": id, "outputs": {}, "extra": {"metadata": {}}, "tags": [], "events": []}]})).await;
    let cleared =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(cleared.outputs.unwrap().text, "{}");
    assert_eq!(cleared.extra.unwrap().text, r#"{"metadata":{}}"#);
    assert_eq!(cleared.events.unwrap().text, "[]");
    assert!(cleared.summary.tags.is_empty());
    assert!(cleared.summary.metadata.is_empty());
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn acceptance_same_run_id_is_independent_across_workspaces() {
    let f = Fixture::new().await;
    let app = f.router();
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other.scope();
    let key =
        f.pg.meta
            .api_keys()
            .create(&other_scope, "other", None)
            .await
            .unwrap()
            .key;
    let id = RunId::new_v7();
    for (scope, credential, name) in [
        (&f.scope, f.key.as_str(), "first"),
        (&other_scope, key.expose().as_str(), "second"),
    ] {
        let post = root_run(id, ago(5), "shared-name", name, "chain");
        let answer = send(
            &app,
            request(
                Method::POST,
                "/langsmith/runs/batch",
                Some(credential),
                Some(&json!({"post": [post]})),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
        let stored =
            f.ch.storage
                .get_run(scope, id, None)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.summary.name.as_deref(), Some(name));
    }
    let first =
        f.ch.storage
            .get_run(&f.scope, id, None)
            .await
            .unwrap()
            .unwrap();
    let second =
        f.ch.storage
            .get_run(&other_scope, id, None)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(first.summary.name.as_deref(), Some("first"));
    assert_eq!(second.summary.name.as_deref(), Some("second"));
    assert_ne!(first.summary.project_id, second.summary.project_id);
    f.drop().await;
}
