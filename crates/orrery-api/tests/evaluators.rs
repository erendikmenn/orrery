//! Evaluators and evaluator rules through the orrery API against real
//! ClickHouse and Postgres: output order, tenant isolation, and what
//! deletes cancel (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod support;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use orrery_core::ids::RuleId;
use orrery_core::job::{JobKind, JobStatus, Priority};
use orrery_queue::{JobFilter, JobQueue, NewJob, QueueConfig};
use serde_json::json;
use support::{Fixture, request, send};

const PREFIX: &str = orrery_api::v1::PREFIX;

/// A judge whose properties are written out of alphabetical order, as
/// raw JSON text (a `Value` would sort them).
const JUDGE: &str = r#"{"name": "judge", "kind": "code", "feedback_keys": ["zeta", "alpha"],
    "config": {"source": "def evaluate(run, example):\n    return {'key': 'zeta', 'score': 1}\n"}}"#;

fn raw(uri: &str, key: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("x-api-key", key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_judge_keeps_its_output_order_and_tenants_stay_apart() {
    let f = Fixture::new().await;
    let router = f.router();
    let judge = r#"{"name": "ordered", "kind": "llm_judge",
        "provider_credential_id": "CREDENTIAL",
        "config": {"model": "m", "messages": [{"role": "user", "content": "{{outputs}}"}],
            "output_schema": {"type": "object", "properties": {
                "zeta": {"type": "string"}, "alpha": {"type": "boolean"},
                "mid": {"type": "number"}}}, "comment_field": "zeta"}}"#;
    // A judge needs a credential of the workspace (the meta store creates
    // one without the API's master key).
    let credential =
        f.pg.meta
            .provider_credentials()
            .create(
                &f.scope,
                orrery_meta::NewCredential {
                    name: "c".to_owned(),
                    base_url: "https://openrouter.ai/api/v1".to_owned(),
                    default_model: None,
                    extra_headers: std::collections::BTreeMap::new(),
                    requests_per_minute: None,
                    tokens_per_minute: None,
                    api_key: orrery_core::secret::SecretString::new("sk".to_owned()),
                },
                &orrery_core::crypto::LocalKeyWrapper::new(
                    orrery_core::crypto::MasterKey::new(&[1; 32]).unwrap(),
                    Vec::new(),
                ),
            )
            .await
            .unwrap()
            .id;
    let judge = judge.replace("CREDENTIAL", &credential.to_string());
    let created = send(
        &router,
        raw(&format!("{PREFIX}/evaluators"), &f.key, &judge),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["feedback_keys"], json!(["alpha", "mid"]));
    let text = String::from_utf8(created.bytes.clone()).unwrap();
    let (zeta, alpha) = (
        text.find("\"zeta\"").unwrap(),
        text.find("\"alpha\"").unwrap(),
    );
    assert!(zeta < alpha, "{text}");
    let id = created.body["id"].as_str().unwrap().to_owned();
    let read = send(
        &router,
        request(
            Method::GET,
            &format!("{PREFIX}/evaluators/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    let text = String::from_utf8(read.bytes).unwrap();
    assert!(text.find("\"zeta\"").unwrap() < text.find("\"alpha\"").unwrap());
    let revision = send(
        &router,
        request(
            Method::GET,
            &format!("{PREFIX}/evaluators/{id}/revisions/1"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    let text = String::from_utf8(revision.bytes).unwrap();
    assert!(text.find("\"zeta\"").unwrap() < text.find("\"alpha\"").unwrap());

    // Another workspace sees none of it, and cannot use its credential.
    let org = f.pg.meta.organizations().create("other").await.unwrap();
    let workspace =
        f.pg.meta
            .workspaces()
            .create(org.id, "other")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = workspace.scope();
    let other =
        f.pg.meta
            .api_keys()
            .create(&other_scope, "k", None)
            .await
            .unwrap()
            .key
            .expose()
            .clone();
    for uri in [
        format!("{PREFIX}/evaluators/{id}"),
        format!("{PREFIX}/evaluators/{id}/revisions/1"),
    ] {
        let answer = send(&router, request(Method::GET, &uri, Some(&other), None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let listed = send(
        &router,
        request(
            Method::GET,
            &format!("{PREFIX}/evaluators"),
            Some(&other),
            None,
        ),
    )
    .await;
    assert_eq!(listed.body["items"], json!([]));
    let stolen = send(
        &router,
        raw(&format!("{PREFIX}/evaluators"), &other, &judge),
    )
    .await;
    assert_eq!(stolen.status, StatusCode::NOT_FOUND);
    let project =
        f.pg.meta
            .projects()
            .create(&f.scope, orrery_meta::NewProject::named("p"))
            .await
            .unwrap()
            .id;
    let rule = json!({"name": "r", "evaluator_id": id, "target_kind": "project",
                      "project_id": project});
    let foreign = send(
        &router,
        request(
            Method::POST,
            &format!("{PREFIX}/evaluator-rules"),
            Some(&other),
            Some(&rule),
        ),
    )
    .await;
    assert_eq!(foreign.status, StatusCode::NOT_FOUND);
    let created = send(
        &router,
        request(
            Method::POST,
            &format!("{PREFIX}/evaluator-rules"),
            Some(&f.key),
            Some(&rule),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let rule_id = created.body["id"].as_str().unwrap();
    for (method, uri) in [
        (Method::GET, format!("{PREFIX}/evaluator-rules/{rule_id}")),
        (
            Method::GET,
            format!("{PREFIX}/evaluator-rules/{rule_id}/stats"),
        ),
        (
            Method::DELETE,
            format!("{PREFIX}/evaluator-rules/{rule_id}"),
        ),
    ] {
        let answer = send(&router, request(method, &uri, Some(&other), None)).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{uri}");
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deletes_cancel_the_queued_jobs_of_their_rules() {
    let f = Fixture::new().await;
    let router = f.router();
    let created = send(&router, raw(&format!("{PREFIX}/evaluators"), &f.key, JUDGE)).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let evaluator = created.body["id"].as_str().unwrap().to_owned();
    let project =
        f.pg.meta
            .projects()
            .create(&f.scope, orrery_meta::NewProject::named("p"))
            .await
            .unwrap()
            .id;
    let mut rules = Vec::new();
    for name in ["a", "b"] {
        let rule = json!({"name": name, "evaluator_id": evaluator, "target_kind": "project",
                          "project_id": project});
        let answer = send(
            &router,
            request(
                Method::POST,
                &format!("{PREFIX}/evaluator-rules"),
                Some(&f.key),
                Some(&rule),
            ),
        )
        .await;
        let id: RuleId = answer.body["id"].as_str().unwrap().parse().unwrap();
        rules.push(id);
    }
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let kind = JobKind::new(JobKind::EVALUATE_RUN).unwrap();
    let mut jobs = Vec::new();
    for rule in &rules {
        for i in 0..2 {
            let mut job = NewJob::new(kind.clone(), format!("{rule}-{i}"));
            job.rule_id = Some(*rule);
            job.priority = Priority::Interactive;
            jobs.push(job);
        }
    }
    queue.enqueue(&f.scope, &jobs).await.unwrap();
    let statuses = |rule: RuleId| {
        let queue = queue.clone();
        let scope = f.scope;
        async move {
            let filter = JobFilter {
                rule_id: Some(rule),
                ..JobFilter::default()
            };
            queue
                .list(&scope, &filter, 50, None)
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|job| job.status)
                .collect::<Vec<_>>()
        }
    };

    // Deleting a rule cancels its queued jobs, not the other rule's.
    let deleted = send(
        &router,
        request(
            Method::DELETE,
            &format!("{PREFIX}/evaluator-rules/{}", rules[0]),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let all: Vec<JobStatus> = queue
        .list(&f.scope, &JobFilter::default(), 50, None)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|job| job.status)
        .collect();
    assert_eq!(
        all.iter().filter(|s| **s == JobStatus::Cancelled).count(),
        2
    );
    assert_eq!(statuses(rules[1]).await, [JobStatus::Queued; 2]);

    // Deleting the evaluator deletes its other rule and cancels its jobs.
    let deleted = send(
        &router,
        request(
            Method::DELETE,
            &format!("{PREFIX}/evaluators/{evaluator}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let gone = send(
        &router,
        request(
            Method::GET,
            &format!("{PREFIX}/evaluator-rules/{}", rules[1]),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    let all: Vec<JobStatus> = queue
        .list(&f.scope, &JobFilter::default(), 50, None)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|job| job.status)
        .collect();
    assert_eq!(all, [JobStatus::Cancelled; 4]);
    f.drop().await;
}
