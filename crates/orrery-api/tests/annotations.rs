//! Human reviews and SDK queue membership over real Postgres/ClickHouse.
#![allow(
    clippy::expect_used,
    clippy::disallowed_methods,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::too_many_lines
)]
mod support;

use axum::{
    Router,
    http::{Method, StatusCode},
};
use orrery_core::ids::RunId;
use serde_json::{Value, json};
use support::{Fixture, ago, ended, request, root_run, send};

async fn call(
    f: &Fixture,
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
    status: StatusCode,
) -> Value {
    let answer = send(router, request(method, uri, Some(&f.key), body)).await;
    assert_eq!(answer.status, status, "{uri}: {}", answer.body);
    answer.body
}
async fn run(f: &Fixture, router: &Router, name: &str) -> Value {
    let id = RunId::new_v7();
    f.ingest_batch(router,&json!({"post":[ended(root_run(id,ago(10),name,"answer","chain"),5,&json!({"answer":"yes"}),None)]})).await;
    call(
        f,
        router,
        Method::GET,
        &format!("/api/v1/runs/{id}"),
        None,
        StatusCode::OK,
    )
    .await
}
async fn config(f: &Fixture, router: &Router, key: &str) {
    call(
        f,
        router,
        Method::PUT,
        &format!("/api/v1/feedback-configs/{key}"),
        Some(&json!({"config":{"type":"continuous","min":0,"max":1}})),
        StatusCode::OK,
    )
    .await;
}
async fn queue(f: &Fixture, router: &Router, name: &str) -> String {
    let value=call(f,router,Method::POST,"/api/v1/annotation-queues",Some(&json!({"name":name,"rubric_items":[{"feedback_key":"quality","is_required":true},{"feedback_key":"notes"}]})),StatusCode::CREATED).await;
    value["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn reviews_validate_all_scores_and_accept_run_and_thread_items_once() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "reviews").await;
    config(&f, &router, "quality").await;
    config(&f, &router, "notes").await;
    let id = queue(&f, &router, "reviews").await;
    let base = format!("/api/v1/annotation-queues/{id}");
    let items=call(&f,&router,Method::POST,&format!("{base}/items"),Some(&json!({"items":[{"target_kind":"run","run_id":run["id"]},{"target_kind":"thread","project_id":run["project_id"],"thread_id":"conversation"}]})),StatusCode::CREATED).await;
    let filtered = call(&f, &router, Method::POST, &format!("{base}/items"), Some(&json!({
        "run_filter": {"project_ids": [run["project_id"]], "time_range": {"from": ago(20), "to": ago(0)}, "root_only": true}, "max_items": 1
    })), StatusCode::CREATED).await;
    assert_eq!(filtered["items"][0]["id"], items["items"][0]["id"]);
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items"),
        Some(&json!({"run_ids": [run["id"], RunId::new_v7()]})),
        StatusCode::NOT_FOUND,
    )
    .await;
    let item = items["items"][0]["id"].as_str().unwrap();
    let thread = items["items"][1]["id"].as_str().unwrap();
    let next = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/next"),
        Some(&json!({"reviewer":"Alice"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(next["id"], item);
    assert_eq!(next["reserved_by"], "Alice");
    let next = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/next"),
        Some(&json!({"reviewer":"Bob"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(next["id"], thread);
    let uri = format!("{base}/items/{item}/submit");
    call(&f,&router,Method::POST,&uri,Some(&json!({"status":"completed","reviewer":"Bob","scores":[{"key":"quality","score":true}]})),StatusCode::CONFLICT).await;
    for scores in [
        json!([{"key":"quality"}]),
        json!([{"key":"quality","score":null,"value":null,"comment":null}]),
        json!([{"key":"quality","value":"not a continuous score"}]),
        json!([{"key":"quality","comment":"comment only"}]),
        json!([]),
        json!([{"key":"quality","score":0.5},{"key":"notes","score":2}]),
        json!([{"key":"quality","score":true},{"key":"quality","score":false}]),
        json!([{"key":"foreign","score":1}]),
    ] {
        call(
            &f,
            &router,
            Method::POST,
            &uri,
            Some(&json!({"status":"completed","reviewer":"Alice","scores":scores})),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let feedback_uri = format!("/api/v1/feedback?run_id={}", run["id"].as_str().unwrap());
    assert!(
        call(
            &f,
            &router,
            Method::GET,
            &feedback_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let review=call(&f,&router,Method::POST,&uri,Some(&json!({"status":"completed","reviewer":"Alice","scores":[{"key":"quality","score":0.5},{"key":"notes","score":1}]})),StatusCode::OK).await;
    assert_eq!(review["item"]["status"], "completed");
    assert_eq!(review["item"]["reserved_by"], Value::Null);
    assert_eq!(review["feedback"][0]["source_user_name"], "Alice");
    assert!(
        review["feedback"][0]["source_user_id"]
            .as_str()
            .unwrap()
            .starts_with("api-key:")
    );
    assert_eq!(
        review["feedback"][0]["source_metadata"],
        json!({"queue_id":id,"item_id":item})
    );
    call(&f,&router,Method::POST,&uri,Some(&json!({"status":"completed","reviewer":"Carol","scores":[{"key":"quality","score":true}]})),StatusCode::CONFLICT).await;
    let stored = call(
        &f,
        &router,
        Method::GET,
        &format!(
            "/api/v1/feedback/{}",
            review["feedback"][0]["id"].as_str().unwrap()
        ),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(stored["score"], 0.5);
    assert_eq!(stored["source_user_name"], "Alice");
    assert_eq!(stored["created_at"], review["feedback"][0]["created_at"]);
    assert_eq!(
        call(
            &f,
            &router,
            Method::GET,
            &feedback_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let threaded=call(&f,&router,Method::POST,&format!("{base}/items/{thread}/submit"),Some(&json!({"status":"completed","reviewer":"Bob","scores":[{"key":"quality","score":true}]})),StatusCode::OK).await;
    assert_eq!(threaded["feedback"][0]["target"], "thread");
    assert_eq!(threaded["feedback"][0]["thread_id"], "conversation");
    assert_eq!(threaded["feedback"][0]["run_id"], Value::Null);
    let threaded_uri = format!(
        "/api/v1/feedback?project_id={}&thread_id=conversation",
        run["project_id"].as_str().unwrap()
    );
    assert_eq!(
        call(
            &f,
            &router,
            Method::GET,
            &threaded_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let progress = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(
        progress["item_counts"],
        json!({"pending":0,"completed":2,"skipped":0,"reserved":0})
    );
    call(
        &f,
        &router,
        Method::DELETE,
        &base,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    assert_eq!(
        call(
            &f,
            &router,
            Method::GET,
            &feedback_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    call(
        &f,
        &router,
        Method::DELETE,
        "/api/v1/feedback-configs/quality",
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn review_and_example_copy_work_with_one_metadata_connection() {
    use orrery_api::{ApiConfig, AppParts, AppState};
    use std::sync::Arc;
    let f = Fixture::new().await;
    let mut config = f.pg.config.clone();
    config.max_connections = 1;
    let meta = orrery_meta::MetaStore::new(orrery_meta::connect(&config).await.unwrap());
    let router = orrery_api::router(AppState::new(AppParts {
        storage: Arc::new(f.ch.storage.clone()),
        meta: meta.clone(),
        blob: f.blob.clone(),
        archive: Arc::clone(&f.archive),
        auth: Arc::clone(&f.auth),
        api: Some(ApiConfig::default()),
        ingest: Some(f.ingest.clone()),
        url_signer: None,
        public_url: None,
    }));
    let run = run(&f, &router, "one-connection").await;
    for key in ["quality", "notes"] {
        self::config(&f, &router, key).await;
    }
    let id = queue(&f, &router, "copy").await;
    let dataset = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/datasets",
        Some(&json!({"name":"copies"})),
        StatusCode::CREATED,
    )
    .await;
    let base = format!("/api/v1/annotation-queues/{id}");
    let added = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items"),
        Some(&json!({"run_ids":[run["id"]]})),
        StatusCode::CREATED,
    )
    .await;
    let item = added["items"][0]["id"].as_str().unwrap();
    let body = json!({"status":"completed","scores":[{"key":"quality","score":true}],"add_to_dataset_id":dataset["id"]});
    for status in [StatusCode::OK, StatusCode::CONFLICT] {
        tokio::time::timeout(
            std::time::Duration::from_secs(8),
            call(
                &f,
                &router,
                Method::POST,
                &format!("{base}/items/{item}/submit"),
                Some(&body),
                status,
            ),
        )
        .await
        .unwrap();
    }
    let copies = call(
        &f,
        &router,
        Method::GET,
        &format!(
            "/api/v1/datasets/{}/examples",
            dataset["id"].as_str().unwrap()
        ),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(copies["items"].as_array().unwrap().len(), 1);
    assert_eq!(copies["items"][0]["outputs"], json!({"answer":"yes"}));
    drop(router);
    meta.close().await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn sdk_adapters_and_filters_keep_foreign_ids_hidden() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "sdk-queue").await;
    let config = json!({"feedback_key":"quality","feedback_config":{"type":"continuous","min":0,"max":1},"is_lower_score_better":true});
    let original = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback-configs",
        Some(&config),
        StatusCode::OK,
    )
    .await;
    assert_eq!(original["is_enforced"], true);
    let repeated=call(&f,&router,Method::POST,"/langsmith/feedback-configs",Some(&json!({"feedback_key":"quality","feedback_config":{"type":"continuous","min":0,"max":1}})),StatusCode::OK).await;
    assert_eq!(repeated, original);
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback-configs",
        Some(&json!({"feedback_key":"quality","feedback_config":{"type":"freeform"}})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let patched = call(
        &f,
        &router,
        Method::PATCH,
        "/langsmith/feedback-configs",
        Some(&json!({"feedback_key":"quality","is_lower_score_better":false})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(patched["feedback_config"], original["feedback_config"]);
    assert_eq!(patched["is_lower_score_better"], false);
    let queue = call(
        &f,
        &router,
        Method::POST,
        "/langsmith/annotation-queues",
        Some(&json!({"name":"sdk","rubric_items":[{"feedback_key":"quality","is_required":null}]})),
        StatusCode::OK,
    )
    .await;
    let id = queue["id"].as_str().unwrap();
    let base = format!("/langsmith/annotation-queues/{id}");
    assert_eq!(queue["rubric_items"][0]["is_required"], false);
    let updated = call(
        &f,
        &router,
        Method::PATCH,
        &base,
        Some(&json!({"rubric_items":[{"feedback_key":"quality","is_required":null}]})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["rubric_items"][0]["is_required"], false);

    call(&f,&router,Method::POST,&format!("{base}/runs/by-key"),Some(&json!([{"run_id":run["id"],"session_id":run["project_id"],"start_time":run["start_time"]}])),StatusCode::OK).await;
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/runs"),
        Some(&json!([run["id"]])),
        StatusCode::OK,
    )
    .await;
    let listed = call(
        &f,
        &router,
        Method::GET,
        &format!("{base}/runs?status=needs_my_review&limit=1"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], run["id"]);
    let member = listed[0]["queue_run_id"].as_str().unwrap();
    assert_eq!(
        call(
            &f,
            &router,
            Method::GET,
            &format!("{base}/run/0"),
            None,
            StatusCode::OK
        )
        .await["queue_run_id"],
        member
    );
    assert_eq!(
        call(
            &f,
            &router,
            Method::GET,
            &format!("{base}/size"),
            None,
            StatusCode::OK
        )
        .await,
        json!({"size":1})
    );
    call(
        &f,
        &router,
        Method::PATCH,
        &base,
        Some(&json!({"description":"updated"})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        call(&f, &router, Method::GET, &base, None, StatusCode::OK).await["name"],
        "sdk"
    );
    let other =
        f.pg.meta
            .workspaces()
            .create(f.organization, "other")
            .await
            .unwrap();
    let other_key =
        f.pg.meta
            .api_keys()
            .create(&other.scope(), "other", None)
            .await
            .unwrap();
    for (method, path, body) in [
        (Method::GET, base.clone(), None),
        (Method::PATCH, base.clone(), Some(json!({"name":"stolen"}))),
        (Method::DELETE, base.clone(), None),
        (Method::GET, format!("{base}/runs"), None),
        (
            Method::POST,
            format!("{base}/runs"),
            Some(json!([run["id"]])),
        ),
        (Method::GET, format!("{base}/run/0"), None),
        (Method::DELETE, format!("{base}/runs/{member}"), None),
        (Method::GET, format!("/api/v1/annotation-queues/{id}"), None),
        (
            Method::POST,
            format!("/api/v1/annotation-queues/{id}/items/next"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/v1/annotation-queues/{id}/items/{member}/submit"),
            Some(json!({"status":"skipped"})),
        ),
    ] {
        let answer = send(
            &router,
            request(method, &path, Some(other_key.key.expose()), body.as_ref()),
        )
        .await;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            answer.body
        );
    }
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/runs"),
        Some(&json!([])),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    // JS's camelCase config is enforced on direct creates.
    let feedback = json!({"run_id":run["id"],"key":"js-config","score":2,"feedbackConfig":{"type":"continuous","min":0,"max":1}});
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(&feedback),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    let feedback = json!({"run_id":run["id"],"key":"js-config","score":true,"feedbackConfig":{"type":"continuous","min":0,"max":1}});
    call(
        &f,
        &router,
        Method::POST,
        "/langsmith/feedback",
        Some(&feedback),
        StatusCode::OK,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("{base}/runs/{member}"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        &base,
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::DELETE,
        "/langsmith/feedback-configs?feedback_key=quality",
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn required_categorical_and_freeform_items_need_typed_answers() {
    let f = Fixture::new().await;
    let router = f.router();
    let target = run(&f, &router, "required-types").await;
    for (kind, definition, invalid, valid) in [
        (
            "categorical",
            json!({"type":"categorical","categories":[{"value":0,"label":"no"},{"value":1,"label":"yes"}]}),
            vec![
                json!({}),
                json!({"comment":"yes"}),
                json!({"value":"unknown"}),
            ],
            vec![json!({"score":false}), json!({"value":"yes"})],
        ),
        (
            "freeform",
            json!({"type":"freeform"}),
            vec![
                json!({}),
                json!({"value":null}),
                json!({"comment":"  "}),
                json!({"value":" "}),
                json!({"correction":{"a":1}}),
            ],
            vec![
                json!({"score":0}),
                json!({"value":false}),
                json!({"comment":"answer"}),
            ],
        ),
    ] {
        call(
            &f,
            &router,
            Method::PUT,
            &format!("/api/v1/feedback-configs/{kind}"),
            Some(&json!({"config":definition})),
            StatusCode::OK,
        )
        .await;
        let queue = call(
            &f,
            &router,
            Method::POST,
            "/api/v1/annotation-queues",
            Some(&json!({"name":kind,"rubric_items":[{"feedback_key":kind,"is_required":true}]})),
            StatusCode::CREATED,
        )
        .await;
        let base = format!(
            "/api/v1/annotation-queues/{}",
            queue["id"].as_str().unwrap()
        );
        let items = call(
            &f,
            &router,
            Method::POST,
            &format!("{base}/items"),
            Some(&json!({"run_ids":[target["id"]]})),
            StatusCode::CREATED,
        )
        .await;
        let mut uri = format!(
            "{base}/items/{}/submit",
            items["items"][0]["id"].as_str().unwrap()
        );
        for (answers, status) in [(invalid, StatusCode::BAD_REQUEST), (valid, StatusCode::OK)] {
            for mut answer in answers {
                if status == StatusCode::OK {
                    let fresh = call(&f, &router, Method::POST, &format!("{base}/items"), Some(&json!({"items":[{"target_kind":"thread","project_id":target["project_id"],"thread_id":uuid::Uuid::now_v7().to_string()}]})), StatusCode::CREATED).await;
                    uri = format!(
                        "{base}/items/{}/submit",
                        fresh["items"][0]["id"].as_str().unwrap()
                    );
                }
                answer["key"] = json!(kind);
                call(
                    &f,
                    &router,
                    Method::POST,
                    &uri,
                    Some(&json!({"status":"completed","scores":[answer]})),
                    status,
                )
                .await;
            }
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deleted_project_items_are_hidden_and_submission_has_no_feedback_side_effect() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = run(&f, &router, "deleted-annotation-project").await;
    config(&f, &router, "quality").await;
    config(&f, &router, "notes").await;
    let id = queue(&f, &router, "deleted-project").await;
    let base = format!("/api/v1/annotation-queues/{id}");
    let items = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items"),
        Some(&json!({"items":[{"target_kind":"run","run_id":run["id"]}]})),
        StatusCode::CREATED,
    )
    .await;
    let item = items["items"][0]["id"].as_str().unwrap();
    call(
        &f,
        &router,
        Method::DELETE,
        &format!("/api/v1/projects/{}", run["project_id"].as_str().unwrap()),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/next"),
        Some(&json!({})),
        StatusCode::NO_CONTENT,
    )
    .await;
    let listed = call(
        &f,
        &router,
        Method::GET,
        &format!("{base}/items"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["items"], json!([]));
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/{item}/submit"),
        Some(&json!({"status":"completed","scores":[{"key":"quality","score":1}]})),
        StatusCode::NOT_FOUND,
    )
    .await;
    let feedback = call(
        &f,
        &router,
        Method::GET,
        &format!("/api/v1/feedback?run_id={}", run["id"].as_str().unwrap()),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(feedback["items"], json!([]));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn progress_and_the_sdk_size_omit_the_items_of_a_deleted_project() {
    let f = Fixture::new().await;
    let router = f.router();
    let mut runs = Vec::new();
    for _ in 0..4 {
        runs.push(run(&f, &router, "counted-away").await);
    }
    let kept = run(&f, &router, "counted-kept").await;
    config(&f, &router, "quality").await;
    config(&f, &router, "notes").await;
    let id = queue(&f, &router, "counted").await;
    let base = format!("/api/v1/annotation-queues/{id}");
    let mut items = Vec::new();
    for target in runs.iter().chain([&kept]) {
        let added = call(
            &f,
            &router,
            Method::POST,
            &format!("{base}/items"),
            Some(&json!({"items":[{"target_kind":"run","run_id":target["id"]}]})),
            StatusCode::CREATED,
        )
        .await;
        items.push(added["items"][0]["id"].as_str().unwrap().to_owned());
    }
    let review = json!({"status":"completed","scores":[{"key":"quality","score":1}]});
    for (item, body) in [
        (&items[0], &review),
        (&items[1], &json!({"status":"skipped"})),
    ] {
        call(
            &f,
            &router,
            Method::POST,
            &format!("{base}/items/{item}/submit"),
            Some(body),
            StatusCode::OK,
        )
        .await;
    }
    // Reserves the oldest pending item, one of the project to be deleted.
    let next = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/next"),
        Some(&json!({})),
        StatusCode::OK,
    )
    .await;
    assert_eq!(next["id"].as_str().unwrap(), items[2]);
    let size = format!("/langsmith/annotation-queues/{id}/size");
    let read = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(
        read["item_counts"],
        json!({"pending":3,"completed":1,"skipped":1,"reserved":1})
    );
    assert_eq!(
        call(&f, &router, Method::GET, &size, None, StatusCode::OK).await,
        json!({"size":3})
    );

    call(
        &f,
        &router,
        Method::DELETE,
        &format!(
            "/api/v1/projects/{}",
            runs[0]["project_id"].as_str().unwrap()
        ),
        None,
        StatusCode::NO_CONTENT,
    )
    .await;
    let read = call(&f, &router, Method::GET, &base, None, StatusCode::OK).await;
    assert_eq!(
        read["item_counts"],
        json!({"pending":1,"completed":0,"skipped":0,"reserved":0})
    );
    assert_eq!(
        call(&f, &router, Method::GET, &size, None, StatusCode::OK).await,
        json!({"size":1})
    );
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn copies_require_opt_in_and_interrupted_submissions_retry_once() {
    let f = Fixture::new().await;
    let router = f.router();
    config(&f, &router, "quality").await;
    config(&f, &router, "notes").await;
    let first = run(&f, &router, "copy-recovery").await;
    let second = run(&f, &router, "copy-recovery").await;
    let id = queue(&f, &router, "copy-recovery").await;
    let base = format!("/api/v1/annotation-queues/{id}");
    let dataset = call(
        &f,
        &router,
        Method::POST,
        "/api/v1/datasets",
        Some(&json!({"name":"copy-recovery"})),
        StatusCode::CREATED,
    )
    .await;
    call(
        &f,
        &router,
        Method::PUT,
        &base,
        Some(&json!({"name":"copy-recovery","default_dataset_id":dataset["id"],"rubric_items":[{"feedback_key":"quality","is_required":true},{"feedback_key":"notes"}]})),
        StatusCode::OK,
    )
    .await;
    let added = call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items"),
        Some(&json!({"run_ids":[first["id"], second["id"]]})),
        StatusCode::CREATED,
    )
    .await;
    let item = added["items"][0]["id"].as_str().unwrap();
    let other = added["items"][1]["id"].as_str().unwrap();
    let scores = json!([{"key":"quality","score":0.5}]);
    call(
        &f,
        &router,
        Method::POST,
        &format!("{base}/items/{item}/submit"),
        Some(&json!({"status":"completed","scores":scores})),
        StatusCode::OK,
    )
    .await;
    let examples_uri = format!(
        "/api/v1/datasets/{}/examples",
        dataset["id"].as_str().unwrap()
    );
    assert!(
        call(
            &f,
            &router,
            Method::GET,
            &examples_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let uri = format!("{base}/items/{other}/submit");
    // Optional config validation happens after preparing the example revision;
    // the shared transaction must roll that revision back without feedback.
    call(&f, &router, Method::POST, &uri, Some(&json!({"status":"completed","add_to_dataset":true,"scores":[{"key":"quality","score":0.5},{"key":"notes","score":2}]})), StatusCode::BAD_REQUEST).await;
    assert!(
        call(
            &f,
            &router,
            Method::GET,
            &examples_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let feedback_uri = format!("/api/v1/feedback?run_id={}", second["id"].as_str().unwrap());
    assert!(
        call(
            &f,
            &router,
            Method::GET,
            &feedback_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // A real metadata failure after durable feedback simulates interruption at
    // the cross-store boundary. No completed item or example may escape.
    orrery_meta::testing::interrupt_annotation_review(&f.pg.meta, true).await;
    let body = json!({"status":"completed","add_to_dataset":true,"scores":scores});
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&body),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert!(
        call(
            &f,
            &router,
            Method::GET,
            &examples_uri,
            None,
            StatusCode::OK
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let partial = call(
        &f,
        &router,
        Method::GET,
        &feedback_uri,
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(partial["items"].as_array().unwrap().len(), 1);
    let pending = call(
        &f,
        &router,
        Method::GET,
        &format!("{base}/items?status=pending"),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(pending["items"][0]["id"], other);
    orrery_meta::testing::interrupt_annotation_review(&f.pg.meta, false).await;

    let (left, right) = tokio::join!(
        send(
            &router,
            request(Method::POST, &uri, Some(&f.key), Some(&body))
        ),
        send(
            &router,
            request(Method::POST, &uri, Some(&f.key), Some(&body))
        ),
    );
    let mut statuses = [left.status.as_u16(), right.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    let copied = call(
        &f,
        &router,
        Method::GET,
        &examples_uri,
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(copied["items"].as_array().unwrap().len(), 1);
    let feedback = call(
        &f,
        &router,
        Method::GET,
        &feedback_uri,
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(feedback["items"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["items"][0]["id"], partial["items"][0]["id"]);
    assert_eq!(
        feedback["items"][0]["created_at"],
        partial["items"][0]["created_at"]
    );
    call(
        &f,
        &router,
        Method::POST,
        &uri,
        Some(&json!({"status":"skipped"})),
        StatusCode::CONFLICT,
    )
    .await;
    f.drop().await;
}
