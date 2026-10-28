//! The LangSmith-compatible management and read endpoints over HTTP
//! (`docs/contracts/langsmith-compat.md` sections 5 and 9), against real
//! ClickHouse and Postgres.

// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use serde_json::{Value, json};
use support::{Fixture, ago, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn sessions_are_created_read_listed_patched_and_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let workspace = f.scope.workspace_id().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let create = json!({
        "name": "ls-project", "id": id, "description": "first",
        "extra": {"metadata": {"team": "a"}, "__progress": {"forged": true}},
        "num_examples": 3, "num_repetitions": 2, "evaluator_keys": ["correctness"],
        "tag_value_ids": null,
    });
    let answer = send(
        &router,
        request(Method::POST, "/langsmith/sessions", key, Some(&create)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let session = answer.body;
    assert_eq!(session["id"], id);
    assert_eq!(session["tenant_id"], workspace);
    assert!(session["reference_dataset_id"].is_null());
    assert!(
        session
            .as_object()
            .unwrap()
            .contains_key("reference_dataset_id")
    );
    assert_eq!(
        session["extra"],
        json!({"metadata": {"team": "a"}, "__progress": {
            "num_examples": 3, "num_repetitions": 2, "evaluator_keys": ["correctness"],
        }})
    );

    // A taken name is 409, unless upserting; a taken id is 409 too.
    let answer = send(
        &router,
        request(Method::POST, "/langsmith/sessions", key, Some(&create)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert!(answer.body["detail"].is_string());
    let upsert = json!({"name": "ls-project", "description": "upserted"});
    let answer = send(
        &router,
        request(
            Method::POST,
            "/langsmith/sessions?upsert=true",
            key,
            Some(&upsert),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        (
            answer.body["id"].clone(),
            answer.body["description"].clone()
        ),
        (json!(id), json!("upserted"))
    );
    let same_id = json!({"name": "other name", "id": id});
    let answer = send(
        &router,
        request(Method::POST, "/langsmith/sessions", key, Some(&same_id)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    for bad in [
        json!({"name": ""}),
        json!({"description": "no name"}),
        json!({"name": "x", "id": "nope"}),
    ] {
        let answer = send(
            &router,
            request(Method::POST, "/langsmith/sessions", key, Some(&bad)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }

    // Reads by id and by name; the stats count the project's traces.
    let run = RunId::new_v7();
    let finished = support::ended(
        support::root_run(run, ago(30), "ls-project", "r", "chain"),
        1_500,
        &json!({"ok": true}),
        None,
    );
    f.ingest_batch(&router, &json!({"post": [finished]})).await;
    let uri = format!("/langsmith/sessions/{id}");
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(answer.body.get("run_count").is_none());
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("{uri}?include_stats=true&limit=1"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body["run_count"], 1);
    assert_eq!(answer.body["latency_p50"], 1.5);
    assert_eq!(answer.body["error_rate"], 0.0);
    assert!(answer.body["last_run_start_time"].is_string());
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?name=ls-project&limit=1",
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body.as_array().unwrap().len(), 1);
    assert_eq!(answer.body[0]["id"], id);
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?name=nobody&limit=1",
            key,
            None,
        ),
    )
    .await;
    assert_eq!((answer.status, answer.body), (StatusCode::OK, json!([])));
    let answer = send(
        &router,
        request(Method::GET, "/langsmith/sessions?limit=1", key, None),
    )
    .await;
    assert_eq!(answer.body[0]["tenant_id"], workspace);

    // Filters and offset pages.
    for (name, metadata) in [
        ("list-1", json!({"team": "b"})),
        ("list-2", json!({"team": "b", "x": 1})),
        ("list-3", json!({})),
    ] {
        let body = json!({"name": name, "extra": {"metadata": metadata}});
        let answer = send(
            &router,
            request(Method::POST, "/langsmith/sessions", key, Some(&body)),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK);
    }
    let names = |body: &Value| -> Vec<String> {
        body.as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?name_contains=LIST",
            key,
            None,
        ),
    )
    .await;
    assert_eq!(names(&answer.body), ["list-3", "list-2", "list-1"]);
    let mut paged = Vec::new();
    for offset in [0, 2, 4] {
        let uri = format!("/langsmith/sessions?name_contains=list&limit=2&offset={offset}");
        paged.extend(names(
            &send(&router, request(Method::GET, &uri, key, None))
                .await
                .body,
        ));
    }
    assert_eq!(paged, ["list-3", "list-2", "list-1"]);
    let metadata = "%7B%22team%22%3A%22b%22%7D";
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/langsmith/sessions?metadata={metadata}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(names(&answer.body), ["list-2", "list-1"]);
    let by_ids = format!("/langsmith/sessions?id={id}&id={}", uuid::Uuid::new_v4());
    assert_eq!(
        names(
            &send(&router, request(Method::GET, &by_ids, key, None))
                .await
                .body
        ),
        ["ls-project"]
    );
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?reference_free=false",
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body, json!([]));
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?reference_free=true&include_stats=true",
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body.as_array().unwrap().len(), 5);
    for bad in [
        "limit=101",
        "limit=0",
        "offset=-1",
        "id=nope",
        "metadata=%5B%5D",
        "reference_free=maybe",
    ] {
        let answer = send(
            &router,
            request(
                Method::GET,
                &format!("/langsmith/sessions?{bad}"),
                key,
                None,
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }

    // A patch ignores nulls and keeps orrery's progress key.
    let patch = json!({"name": null, "description": null, "end_time": null,
        "extra": {"metadata": {"team": "c", "dataset_version": "v1"}, "__progress": {"x": 1}}});
    let answer = send(&router, request(Method::PATCH, &uri, key, Some(&patch))).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["name"], "ls-project");
    assert_eq!(answer.body["description"], "upserted");
    assert!(answer.body["end_time"].is_null());
    assert_eq!(
        answer.body["extra"]["metadata"],
        json!({"team": "c", "dataset_version": "v1"})
    );
    assert_eq!(answer.body["extra"]["__progress"]["num_examples"], 3);
    let answer = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?dataset_version=v1",
            key,
            None,
        ),
    )
    .await;
    assert_eq!(names(&answer.body), ["ls-project"]);
    let end = json!({"end_time": "2026-10-27T12:00:00Z", "name": "renamed"});
    let answer = send(&router, request(Method::PATCH, &uri, key, Some(&end))).await;
    assert_eq!(answer.body["end_time"], "2026-10-27T12:00:00.000000Z");
    assert_eq!(answer.body["name"], "renamed");
    let taken = json!({"name": "list-1"});
    assert_eq!(
        send(&router, request(Method::PATCH, &uri, key, Some(&taken)))
            .await
            .status,
        StatusCode::CONFLICT
    );

    // Delete, then 404; unknown and malformed ids.
    assert_eq!(
        send(&router, request(Method::DELETE, &uri, key, None))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    for method in [Method::GET, Method::DELETE] {
        let answer = send(&router, request(method, &uri, key, None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        assert!(answer.body["detail"].is_string());
    }
    let answer = send(&router, request(Method::PATCH, &uri, key, Some(&json!({})))).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(
        &router,
        request(Method::GET, "/langsmith/sessions/nope", key, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    let answer = send(
        &router,
        request(Method::GET, "/langsmith/sessions", None, None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    f.drop().await;
}
