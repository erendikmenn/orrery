//! LangSmith's feedback endpoints over HTTP against real ClickHouse and
//! Postgres (`docs/contracts/langsmith-compat.md` section 6).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenario reads best as one block.
#![allow(clippy::too_many_lines)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::feedback_config::FeedbackConfig;
use orrery_core::ids::{FeedbackId, RunId};
use serde_json::{Value, json};
use support::{Fixture, ago, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_is_created_read_listed_updated_and_deleted() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(run, ago(30), "feedback", "judged", "chain")]}),
    )
    .await;
    let session =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "feedback")
            .await
            .unwrap()
            .unwrap()
            .id;
    let post = |body: Value| {
        send(
            &router,
            request(Method::POST, "/langsmith/feedback", key, Some(&body)),
        )
    };

    // Python's create_feedback(run_id=..., key=..., score=...) body.
    let first = FeedbackId::new_v7();
    let created = post(json!({
        "id": first.to_string(), "run_id": run.to_string(), "trace_id": run.to_string(),
        "key": "correctness", "score": true, "value": "yes", "comment": "right",
        "correction": {"answer": 42},
        "feedback_source": {"type": "api", "metadata": {"via": "test"}},
        "created_at": ago(0).to_rfc3339(), "modified_at": ago(0).to_rfc3339(),
        "extend_trace_retention": true,
    }))
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(created.body["id"], first.to_string());
    assert_eq!(created.body["score"], true);
    assert_eq!(created.body["session_id"], session.to_string());
    assert_eq!(created.body["feedback_source"]["type"], "api");
    assert_eq!(created.body["feedback_source"]["metadata"]["via"], "test");
    // Idempotent by id.
    let again = post(json!({"id": first.to_string(), "run_id": run.to_string(),
                           "key": "correctness", "score": true, "value": "yes"}))
    .await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.body["created_at"], created.body["created_at"]);

    // Feedback on a run not stored yet is accepted, never 404.
    let later = RunId::new_v7();
    let early = post(
        json!({"id": FeedbackId::new_v7().to_string(), "run_id": later.to_string(),
                           "key": "helpfulness", "score": 0.5,
                           "feedback_source": {"type": "model",
                               "metadata": {"__run": {"run_id": RunId::new_v7().to_string()}}}}),
    )
    .await;
    assert_eq!(early.status, StatusCode::OK, "{}", early.body);
    assert!(early.body["session_id"].is_null());

    // Project-level feedback (summary evaluators): run_id null.
    let summary = post(json!({"id": FeedbackId::new_v7().to_string(), "key": "f1",
                             "score": 0.75, "session_id": session.to_string(),
                             "feedback_source": {"type": "model"}}))
    .await;
    assert_eq!(summary.status, StatusCode::OK, "{}", summary.body);
    assert!(summary.body["run_id"].is_null());
    assert!(summary.body["trace_id"].is_null());
    let unknown_session = post(json!({"id": FeedbackId::new_v7().to_string(), "key": "f1",
                                     "session_id": FeedbackId::new_v7().to_string()}))
    .await;
    assert_eq!(unknown_session.status, StatusCode::UNPROCESSABLE_ENTITY);
    // `id` is optional, as in LangSmith's API: the server assigns one.
    let assigned = post(json!({"key": "k", "run_id": run.to_string(), "score": 1})).await;
    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    let assigned_id: FeedbackId = assigned.body["id"].as_str().unwrap().parse().unwrap();
    let read = send(
        &router,
        request(
            Method::GET,
            &format!("/langsmith/feedback/{assigned_id}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK);
    let removed = send(
        &router,
        request(
            Method::DELETE,
            &format!("/langsmith/feedback/{assigned_id}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(removed.status, StatusCode::OK);
    for bad in [
        json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string()}),
        json!({"id": FeedbackId::new_v7().to_string(), "key": "k"}),
        json!({"id": FeedbackId::new_v7().to_string(), "key": "k", "run_id": run.to_string(),
               "score": "high"}),
    ] {
        let answer = post(bad.clone()).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert!(answer.body["detail"].is_string());
    }
    // Single feedback changes are sent uncompressed; the error names the
    // header and does not suggest the encoding just sent.
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(
        &mut encoder,
        json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string(), "key": "k"})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let gzipped = send(
        &router,
        axum::http::Request::post("/langsmith/feedback")
            .header("x-api-key", &f.key)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header(axum::http::header::CONTENT_ENCODING, "gzip")
            .body(axum::body::Body::from(encoder.finish().unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(gzipped.status, StatusCode::UNPROCESSABLE_ENTITY);
    let detail = gzipped.body["detail"].as_str().unwrap();
    assert!(
        detail.contains("Content-Encoding") && !detail.contains("use gzip"),
        "{detail}"
    );
    // A key with a config: the feedback must fit it (LangSmith's rule).
    let pass_fail = FeedbackConfig::from_json(&json!({"type": "categorical", "categories": [
        {"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}]}))
    .unwrap();
    f.pg.meta
        .feedback_configs()
        .put(&f.scope, "verdict", &pass_fail, false)
        .await
        .unwrap();
    let unfit = post(
        json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string(),
                           "key": "verdict", "score": 0.5}),
    )
    .await;
    assert_eq!(unfit.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(unfit.body["detail"].as_str().unwrap().starts_with("score"));
    let fit = post(
        json!({"id": FeedbackId::new_v7().to_string(), "run_id": run.to_string(),
                         "key": "verdict", "score": 1, "value": "Pass",
                         "feedback_source": {"type": "model"}}),
    )
    .await;
    assert_eq!(fit.status, StatusCode::OK, "{}", fit.body);

    // Read.
    let uri = format!("/langsmith/feedback/{first}");
    let read = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["key"], "correctness");
    assert_eq!(
        read.body["correction"],
        json!(null),
        "the re-create replaced it"
    );
    for (path, status) in [
        (
            format!("/langsmith/feedback/{}", FeedbackId::new_v7()),
            StatusCode::NOT_FOUND,
        ),
        (
            "/langsmith/feedback/not-a-uuid".to_owned(),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let answer = send(&router, request(Method::GET, &path, key, None)).await;
        assert_eq!(answer.status, status, "{path}");
    }

    // Lists: Python sends `run=` without run ids.
    let list = |query: String| {
        let router = router.clone();
        async move {
            let answer = send(
                &router,
                request(
                    Method::GET,
                    &format!("/langsmith/feedback?{query}"),
                    key,
                    None,
                ),
            )
            .await;
            assert_eq!(answer.status, StatusCode::OK, "{query}: {}", answer.body);
            answer.body.as_array().unwrap().len()
        }
    };
    assert_eq!(list(format!("run={run}&limit=100&offset=0")).await, 2);
    assert_eq!(list("run=&limit=100&offset=0".to_owned()).await, 4);
    assert_eq!(list(format!("run={run}&run={later}")).await, 3);
    assert_eq!(list(format!("run={run}&key=verdict")).await, 1);
    assert_eq!(list("source=model".to_owned()).await, 3);
    assert_eq!(list(format!("session={session}")).await, 3);
    assert_eq!(list("limit=3&offset=3".to_owned()).await, 1);
    let bad = send(
        &router,
        request(Method::GET, "/langsmith/feedback?run=nope", key, None),
    )
    .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);

    // PATCH: omitted keys unchanged.
    let patched = send(
        &router,
        request(
            Method::PATCH,
            &uri,
            key,
            Some(&json!({"score": 0.25, "comment": "partly"})),
        ),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    assert_eq!(patched.body["score"], 0.25);
    assert_eq!(patched.body["comment"], "partly");
    assert_eq!(patched.body["value"], "yes");
    let missing = format!("/langsmith/feedback/{}", FeedbackId::new_v7());
    let answer = send(
        &router,
        request(Method::PATCH, &missing, key, Some(&json!({"score": 1}))),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);

    // Another workspace sees none of it.
    let other = f.pg.meta.organizations().create("other").await.unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(other.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_key =
        f.pg.meta
            .api_keys()
            .create(&workspace.scope(), "other", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    let answer = send(&router, request(Method::GET, &uri, Some(&other_key), None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(
        &router,
        request(Method::DELETE, &uri, Some(&other_key), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);

    // DELETE.
    let deleted = send(&router, request(Method::DELETE, &uri, key, None)).await;
    assert_eq!(deleted.status, StatusCode::OK);
    let answer = send(&router, request(Method::GET, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = send(&router, request(Method::DELETE, &uri, key, None)).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_changes_of_one_id_are_never_lost() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(run, ago(30), "races", "judged", "chain")]}),
    )
    .await;
    let call = |method: Method, uri: String, body: Option<Value>| {
        let router = router.clone();
        async move { send(&router, request(method, &uri, key, body.as_ref())).await }
    };
    for _ in 0..10 {
        // Two updates at once: both apply.
        let id = FeedbackId::new_v7();
        let created = call(
            Method::POST,
            "/langsmith/feedback".to_owned(),
            Some(json!({"id": id.to_string(), "run_id": run.to_string(), "key": "k"})),
        )
        .await;
        assert_eq!(created.status, StatusCode::OK, "{}", created.body);
        let uri = format!("/langsmith/feedback/{id}");
        let (score, comment) = tokio::join!(
            call(Method::PATCH, uri.clone(), Some(json!({"score": 1}))),
            call(
                Method::PATCH,
                uri.clone(),
                Some(json!({"comment": "hello"}))
            ),
        );
        assert_eq!(
            (score.status, comment.status),
            (StatusCode::OK, StatusCode::OK)
        );
        let read = call(Method::GET, uri.clone(), None).await;
        assert_eq!(read.body["score"], 1.0, "{}", read.body);
        assert_eq!(read.body["comment"], "hello", "{}", read.body);

        // A delete and an update at once: the entry ends deleted (the
        // update either came first, or found nothing).
        let (deleted, late) = tokio::join!(
            call(Method::DELETE, uri.clone(), None),
            call(Method::PATCH, uri.clone(), Some(json!({"comment": "late"}))),
        );
        assert_eq!(deleted.status, StatusCode::OK);
        assert!(
            [StatusCode::OK, StatusCode::NOT_FOUND].contains(&late.status),
            "{}",
            late.status
        );
        assert_eq!(
            call(Method::GET, uri, None).await.status,
            StatusCode::NOT_FOUND
        );

        // Two first writes of a new id for a run not stored yet, one
        // naming where to file it: one entry.
        let id = FeedbackId::new_v7();
        let later = RunId::new_v7();
        let session =
            f.pg.meta
                .projects()
                .get_by_name(&f.scope, "races")
                .await
                .unwrap()
                .unwrap()
                .id;
        let (hinted, plain) = tokio::join!(
            call(
                Method::POST,
                "/langsmith/feedback".to_owned(),
                Some(
                    json!({"id": id.to_string(), "run_id": later.to_string(), "key": "k",
                            "score": 1, "session_id": session.to_string(),
                            "start_time": ago(5).to_rfc3339()})
                ),
            ),
            call(
                Method::POST,
                "/langsmith/feedback".to_owned(),
                Some(
                    json!({"id": id.to_string(), "run_id": later.to_string(), "key": "k",
                            "score": 0})
                ),
            ),
        );
        assert_eq!(
            (hinted.status, plain.status),
            (StatusCode::OK, StatusCode::OK)
        );
        let listed = call(
            Method::GET,
            format!("/langsmith/feedback?run={later}"),
            None,
        )
        .await;
        assert_eq!(listed.body.as_array().unwrap().len(), 1, "{}", listed.body);
    }
    f.drop().await;
}
