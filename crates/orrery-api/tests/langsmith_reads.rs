//! The LangSmith-compatible management and read endpoints over HTTP
//! (`docs/contracts/langsmith-compat.md` sections 5 and 9), against real
//! ClickHouse and Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod support;

use axum::http::{Method, StatusCode};
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::ids::{EventId, FeedbackId, RequestId, RunId, TraceId};
use orrery_core::run::{EventKind, EventSource, RunEvent, RunFields, RunIdentity};
use orrery_core::time::Timestamp;
use orrery_storage::{Storage as _, WriteBatch};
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
    assert_eq!(answer.body["feedback_stats"], json!({}));
    assert_eq!(answer.body["session_feedback_stats"], json!({}));
    // Feedback on the run and on the session itself (summary scores).
    let mut on_run = NewFeedback::new(FeedbackId::new_v7(), "correctness");
    on_run.run_id = Some(run);
    on_run.score = Some(Score::Bool(true));
    let mut summary = NewFeedback::new(FeedbackId::new_v7(), "precision");
    summary.project_id = Some(id.parse().unwrap());
    summary.score = Some(Score::Number(0.5));
    f.ch.storage
        .create_feedback(&f.scope, vec![on_run, summary])
        .await
        .unwrap();
    let answer = send(
        &router,
        request(Method::GET, &format!("{uri}?include_stats=true"), key, None),
    )
    .await;
    assert_eq!(answer.body["feedback_stats"]["correctness"]["avg"], 1.0);
    assert_eq!(answer.body["session_feedback_stats"]["precision"]["n"], 1);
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
    // The offset ceiling of every compatibility list.
    for (offset, status) in [
        (1_000_000, StatusCode::OK),
        (1_000_001, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let uri = format!("/langsmith/sessions?offset={offset}");
        let answer = send(&router, request(Method::GET, &uri, key, None)).await;
        assert_eq!(answer.status, status, "{uri}");
    }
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

/// `POST /langsmith/runs/query` with `body`; every page, concatenated
/// (the SDKs repeat the body with the next cursor until there is none).
async fn query_all(router: &axum::Router, key: &str, body: &Value) -> Vec<Value> {
    let mut body = body.clone();
    let mut runs = Vec::new();
    for _ in 0..50 {
        let answer = send(
            router,
            request(
                Method::POST,
                "/langsmith/runs/query",
                Some(key),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{body}: {}", answer.body);
        runs.extend(answer.body["runs"].as_array().unwrap().iter().cloned());
        match answer.body["cursors"]["next"].as_str() {
            Some(cursor) => body["cursor"] = json!(cursor),
            None => return runs,
        }
    }
    panic!("pagination did not end");
}

fn ids_of(runs: &[Value]) -> Vec<String> {
    runs.iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Every run validates like the SDK's pydantic `Run`: the required fields
/// are present and never null.
fn assert_valid_runs(runs: &[Value]) {
    for run in runs {
        for field in [
            "id",
            "name",
            "run_type",
            "start_time",
            "trace_id",
            "dotted_order",
        ] {
            assert!(run[field].is_string(), "{field} of {run}");
        }
        assert!(run["inputs"].is_object(), "inputs of {run}");
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_queries_name_at_most_1000_ids_with_or_without_a_session() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(run, ago(60), "id-cap", "root", "chain")]}),
    )
    .await;
    let session =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "id-cap")
            .await
            .unwrap()
            .unwrap()
            .id;
    let ids = |count: usize| -> Vec<String> {
        std::iter::once(run.to_string())
            .chain((1..count).map(|_| RunId::new_v7().to_string()))
            .collect()
    };
    for (count, status) in [(1_000, StatusCode::OK), (1_001, StatusCode::BAD_REQUEST)] {
        for body in [
            json!({"id": ids(count)}),
            json!({"id": ids(count), "session": [session]}),
        ] {
            let answer = send(
                &router,
                request(
                    Method::POST,
                    "/langsmith/runs/query",
                    Some(&f.key),
                    Some(&body),
                ),
            )
            .await;
            assert_eq!(answer.status, status, "{count} ids");
            if status == StatusCode::OK {
                assert_eq!(answer.body["runs"][0]["id"], json!(run));
            } else {
                assert!(answer.body["detail"].as_str().unwrap().contains("1000"));
            }
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runs_are_queried_like_list_runs() {
    use orrery_ingest::testing::otlp;

    let f = Fixture::new().await;
    let router = f.router();
    let key = f.key.as_str();

    // Two LangSmith traces (one failed, one with a big output and tags)
    // and a run whose end arrived without its start.
    let mut posts = Vec::new();
    let mut roots = Vec::new();
    for i in 0..2_i64 {
        let root = RunId::new_v7();
        let start = ago(600 - i * 60);
        let mut create = support::root_run(root, start, "query", &format!("root {i}"), "chain");
        create["tags"] = json!([format!("t{i}")]);
        let order = create["dotted_order"].as_str().unwrap().to_owned();
        let child = RunId::new_v7();
        let llm = support::child_run(
            &support::Child {
                id: child,
                trace: root,
                parent: root,
                parent_order: &order,
                start,
            },
            "query",
            "llm",
            "llm",
        );
        let mut outputs = support::usage(1, 2);
        if i == 1 {
            outputs["text"] = json!("z".repeat(70_000));
        }
        posts.push(support::ended(llm, 20 * (i + 1), &outputs, None));
        posts.push(support::ended(
            create,
            100,
            &json!({"i": i}),
            (i == 0).then_some("broke"),
        ));
        roots.push((root, child));
    }
    let early = RunId::new_v7();
    let early_start = ago(500);
    let end_only = json!({
        "id": early.to_string(), "trace_id": early.to_string(), "session_name": "query",
        "dotted_order": orrery_ingest::testing::dotted_order(None, early_start, early),
        "end_time": ago(499).to_rfc3339(), "outputs": {"late": true},
    });
    f.ingest_batch(&router, &json!({"post": posts, "patch": [end_only]}))
        .await;
    // An OTLP trace: an agent and its chat child store no dotted_order.
    let (trace, agent, chat) = (otlp::trace_id(), otlp::span_id(), otlp::span_id());
    let spans = vec![
        otlp::span(
            trace,
            agent,
            None,
            "agent",
            ago(400),
            Some(ago(398)),
            Vec::new(),
        ),
        otlp::span(
            trace,
            chat,
            Some(agent),
            "chat",
            ago(399),
            Some(ago(398)),
            otlp::attributes(&[("gen_ai.operation.name", json!("chat"))]),
        ),
    ];
    support::export_otlp(&router, key, "query", &otlp::request(Vec::new(), spans)).await;
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "query")
            .await
            .unwrap()
            .unwrap();
    let session = json!([project.id.to_string()]);

    // Every run of the project, newest first, valid and complete.
    let all = query_all(&router, key, &json!({"session": session, "limit": 2})).await;
    assert_eq!(all.len(), 7);
    assert_valid_runs(&all);
    let other_workspace =
        f.pg.meta
            .workspaces()
            .create(f.organization, "foreign-query")
            .await
            .unwrap();
    #[allow(clippy::disallowed_methods)]
    let other_scope = other_workspace.scope();
    let foreign =
        f.pg.meta
            .projects()
            .create(&other_scope, orrery_meta::NewProject::named("foreign"))
            .await
            .unwrap();
    let missing = uuid::Uuid::new_v4();
    for ids in [
        json!([foreign.id]),
        json!([missing]),
        json!([foreign.id, missing]),
    ] {
        assert!(
            query_all(&router, key, &json!({"session": ids}))
                .await
                .is_empty()
        );
    }
    let mixed = query_all(
        &router,
        key,
        &json!({"session": [project.id, foreign.id, missing]}),
    )
    .await;
    assert_eq!(ids_of(&mixed), ids_of(&all));

    let by_id: std::collections::HashMap<String, Value> = all
        .iter()
        .map(|r| (r["id"].as_str().unwrap().to_owned(), r.clone()))
        .collect();
    let early_run = &by_id[&early.to_string()];
    assert_eq!(
        (early_run["name"].clone(), early_run["run_type"].clone()),
        (json!(""), json!("chain"))
    );
    assert_eq!(early_run["outputs"], json!({"late": true}));
    let (agent_id, chat_id) = (
        otlp::run_id(trace, agent).to_string(),
        otlp::run_id(trace, chat).to_string(),
    );
    let (agent_run, chat_run) = (&by_id[&agent_id], &by_id[&chat_id]);
    let agent_order = agent_run["dotted_order"].as_str().unwrap();
    assert!(!agent_order.is_empty());
    assert!(
        chat_run["dotted_order"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{agent_order}."))
    );
    assert_eq!(chat_run["parent_run_ids"], json!([agent_id]));
    assert_eq!(chat_run["run_type"], "llm");
    let big = &by_id[&roots[1].1.to_string()];
    assert_eq!(big["outputs"]["text"].as_str().unwrap().len(), 70_000);
    assert_eq!(
        (big["prompt_tokens"].clone(), big["total_tokens"].clone()),
        (json!(1), json!(3))
    );
    assert_eq!(big["session_id"], project.id.to_string());
    assert_eq!(big["feedback_stats"], json!({}));
    assert!(big["app_path"].is_null());
    let starts: Vec<&str> = all
        .iter()
        .map(|r| r["start_time"].as_str().unwrap())
        .collect();
    let mut sorted = starts.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(starts, sorted);
    let ascending = query_all(&router, key, &json!({"session": session, "order": "asc"})).await;
    assert_eq!(
        ids_of(&ascending),
        ids_of(&all).into_iter().rev().collect::<Vec<_>>()
    );

    // The body's own filters, the filter language and search.
    let ids = |body: Value| {
        let router = router.clone();
        async move { ids_of(&query_all(&router, key, &body).await) }
    };
    let (first_root, first_child) = (roots[0].0.to_string(), roots[0].1.to_string());
    let (second_root, second_child) = (roots[1].0.to_string(), roots[1].1.to_string());
    let mut roots_only = ids(json!({"session": session, "is_root": true})).await;
    roots_only.sort();
    let mut expected = vec![
        first_root.clone(),
        second_root.clone(),
        early.to_string(),
        agent_id.clone(),
    ];
    expected.sort();
    assert_eq!(roots_only, expected);
    assert_eq!(
        ids(json!({"session": session, "error": true})).await,
        std::slice::from_ref(&first_root)
    );
    assert_eq!(
        ids(json!({"session": session, "run_type": "llm", "filter": "has(tags, \"none\")"})).await,
        Vec::<String>::new()
    );
    assert_eq!(
        ids(json!({"session": session, "filter": "and(eq(run_type, \"llm\"), gt(latency, 0.03), lt(latency, 0.5))"}))
            .await,
        std::slice::from_ref(&second_child)
    );
    assert_eq!(
        ids(json!({"session": session, "filter": "has(tags, \"t1\")"})).await,
        std::slice::from_ref(&second_root)
    );
    assert_eq!(
        ids(json!({"session": session, "filter": "eq(status, \"error\")"})).await,
        std::slice::from_ref(&first_root)
    );
    assert_eq!(
        ids(json!({"session": session, "query": "root 0"})).await,
        std::slice::from_ref(&first_root)
    );
    assert_eq!(
        ids(json!({"session": session, "start_time": ago(450).to_rfc3339()}))
            .await
            .len(),
        2
    );

    // Runs named by id, trace or parent, without a session.
    let mut named =
        ids(json!({"id": [first_child, early.to_string(), RunId::new_v7().to_string()]})).await;
    named.sort();
    let mut expected = vec![first_child.clone(), early.to_string()];
    expected.sort();
    assert_eq!(named, expected);
    let mut traced = ids(json!({"trace": second_root})).await;
    traced.sort();
    let mut expected = vec![second_root.clone(), second_child.clone()];
    expected.sort();
    assert_eq!(traced, expected);
    assert_eq!(
        ids(json!({"parent_run": agent_id})).await,
        std::slice::from_ref(&chat_id)
    );
    assert_eq!(
        ids(json!({"trace": RunId::new_v7().to_string()})).await,
        Vec::<String>::new()
    );
    assert_eq!(
        ids(json!({"session": [uuid::Uuid::new_v4().to_string()]})).await,
        Vec::<String>::new()
    );

    // A selection returns the required fields and the selected ones.
    let selected = query_all(
        &router,
        key,
        &json!({"session": session, "select": ["status"], "limit": 100}),
    )
    .await;
    assert_eq!(selected.len(), 7);
    for run in &selected {
        let mut fields: Vec<&str> = run
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "dotted_order",
                "id",
                "name",
                "run_type",
                "start_time",
                "status",
                "trace_id"
            ]
        );
    }

    // A limit over the page size, or 0, is a full page: the SDKs send
    // the caller's own limit and stop at it themselves.
    for limit in [0, 101, 500] {
        let answer = send(
            &router,
            request(
                Method::POST,
                "/langsmith/runs/query",
                Some(key),
                Some(&json!({"session": session, "limit": limit})),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{limit}: {}", answer.body);
        assert_eq!(answer.body["runs"].as_array().unwrap().len(), 7, "{limit}");
    }

    // Refusals name the part.
    for (body, part) in [
        (
            json!({"session": session, "filter": "eq(secret, \"x\")"}),
            "`secret`",
        ),
        (
            json!({"session": session, "trace_filter": "eq(name, \"x\")"}),
            "trace_filter",
        ),
        (json!({"session": session, "order": "up"}), "order"),
        (json!({"session": session, "cursor": "bogus"}), "cursor"),
        (json!({"run_type": "llm"}), "session"),
    ] {
        let answer = send(
            &router,
            request(
                Method::POST,
                "/langsmith/runs/query",
                Some(key),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            answer.body["detail"].as_str().unwrap().contains(part),
            "{body}: {}",
            answer.body
        );
    }
    let answer = send(
        &router,
        request(
            Method::POST,
            "/langsmith/runs/query",
            Some(key),
            Some(&json!({"session": "nope"})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    f.drop().await;
}

/// A root run of project `session`, started `seconds_ago`.
fn root_run(session: &str, seconds_ago: i64) -> (RunId, Value) {
    let id = RunId::new_v7();
    let start = ago(seconds_ago);
    let run = json!({
        "id": id.to_string(), "trace_id": id.to_string(),
        "dotted_order": orrery_ingest::testing::dotted_order(None, start, id),
        "name": "r", "run_type": "chain", "start_time": start.to_rfc3339(),
        "session_name": session,
    });
    (id, run)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn runs_sent_after_a_project_is_deleted_or_renamed_never_reach_it() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let project_of = |run: RunId| {
        let storage = f.ch.storage.clone();
        let scope = f.scope;
        async move {
            use orrery_storage::Storage as _;
            storage
                .get_run(&scope, run, None)
                .await
                .unwrap()
                .unwrap()
                .summary
                .project_id
        }
    };
    let (first, run) = root_run("doomed", 10);
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let doomed = project_of(first).await;

    // Deleted through LangSmith: the name is free at once, and the next
    // run naming it creates a new project.
    let answer = send(
        &router,
        request(
            Method::DELETE,
            &format!("/langsmith/sessions/{doomed}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let (second, run) = root_run("doomed", 9);
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let reborn = project_of(second).await;
    assert_ne!(reborn, doomed);
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/langsmith/sessions/{reborn}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.body["name"], "doomed");
    // Its id is unknown at once too.
    let (_, mut run) = root_run("ignored", 8);
    run["session_id"] = json!(doomed.to_string());
    run.as_object_mut().unwrap().remove("session_name");
    let answer = send(
        &router,
        request(Method::POST, "/langsmith/runs", key, Some(&run)),
    )
    .await;
    assert_eq!(
        answer.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        answer.body
    );

    // Renamed through LangSmith: the old name is free at once.
    let answer = send(
        &router,
        request(
            Method::PATCH,
            &format!("/langsmith/sessions/{reborn}"),
            key,
            Some(&json!({"name": "renamed"})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let (third, run) = root_run("doomed", 7);
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let third_project = project_of(third).await;
    assert_ne!(third_project, reborn);

    // Deleted and renamed through the orrery API: the same.
    let answer = send(
        &router,
        request(
            Method::DELETE,
            &format!("/api/v1/projects/{third_project}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let (fourth, run) = root_run("doomed", 6);
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let fourth_project = project_of(fourth).await;
    assert_ne!(fourth_project, third_project);
    let answer = send(
        &router,
        request(
            Method::PATCH,
            &format!("/api/v1/projects/{fourth_project}"),
            key,
            Some(&json!({"name": "renamed-again"})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let (fifth, run) = root_run("doomed", 5);
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    assert_ne!(project_of(fifth).await, fourth_project);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn payload_reads_wait_for_room_in_the_read_budget() {
    let f = Fixture::new().await;
    let state = f.state(orrery_api::ApiConfig {
        read_buffer_bytes: 1 << 20,
        read_buffer_wait: std::time::Duration::from_millis(50),
        ..orrery_api::ApiConfig::default()
    });
    let router = orrery_api::router(state.clone());
    let key = Some(f.key.as_str());
    // A run whose inputs are offloaded (over 64 KiB).
    let (id, mut run) = root_run("read-budget", 10);
    run["inputs"] = json!({"text": "x".repeat(100_000)});
    f.ingest_batch(&router, &json!({"post": [run]})).await;
    let reads = || {
        [
            request(Method::GET, &format!("/langsmith/runs/{id}"), key, None),
            request(
                Method::POST,
                "/langsmith/runs/query",
                key,
                Some(&json!({"id": [id.to_string()]})),
            ),
            request(
                Method::GET,
                &format!("/api/v1/runs/{id}/payloads/inputs"),
                key,
                None,
            ),
        ]
    };

    // Other reads hold the whole budget: these are answered 429 with
    // Retry-After once the wait runs out.
    let mut held = state.read_budget().reservation();
    held.ensure(1 << 20).await.unwrap();
    for read in reads() {
        let answer = send(&router, read).await;
        assert_eq!(
            answer.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            answer.body
        );
        assert!(answer.headers.contains_key("retry-after"));
    }
    // With room, they are served (the inputs whole) and release it.
    drop(held);
    for read in reads() {
        let answer = send(&router, read).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    }
    assert_eq!(state.read_budget().available(), 1 << 20);
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_query_by_id_shows_the_same_identity_as_a_read_by_id() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    let start = ago(30);
    // The create, and a producer's conflicting identity in another project.
    f.ingest_batch(
        &router,
        &json!({"post": [support::root_run(run, start, "identity-first", "first", "llm")]}),
    )
    .await;
    let projects = f.pg.meta.projects();
    let winner = projects
        .get_by_name(&f.scope, "identity-first")
        .await
        .unwrap()
        .unwrap();
    let loser = projects
        .get_or_create(&f.scope, "identity-second")
        .await
        .unwrap();
    let request_id = RequestId::new_v7();
    let conflict = RunEvent {
        event_time: start,
        identity: RunIdentity {
            workspace_id: f.scope.workspace_id(),
            project_id: loser.id,
            trace_id: TraceId::from_uuid(run.as_uuid()),
            run_id: run,
            start_time: ago(40),
        },
        event_id: EventId::derive(request_id, 0),
        seq: f.ch.storage.seq_clock().next(),
        kind: EventKind::Update,
        received_at: Timestamp::now(),
        source: EventSource::Langsmith,
        request_id,
        fields: RunFields {
            name: Some("second".to_owned()),
            ..RunFields::default()
        },
    };
    f.ch.storage
        .write(WriteBatch::of_events(f.scope, vec![conflict]))
        .await
        .unwrap();
    let stored = f.ch.storage.run_identities(&f.scope, &[run]).await.unwrap();
    assert_eq!(stored.len(), 2, "{stored:?}");

    let read = send(
        &router,
        request(
            Method::GET,
            &format!("/langsmith/runs/{run}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(read.body["session_id"], json!(winner.id));
    let query = |body: serde_json::Value| {
        send(
            &router,
            request(
                Method::POST,
                "/langsmith/runs/query",
                Some(&f.key),
                Some(&body),
            ),
        )
    };
    let by_id = query(json!({"id": [run]})).await;
    assert_eq!(by_id.status, StatusCode::OK, "{}", by_id.body);
    let runs = by_id.body["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["session_id"], json!(winner.id));
    assert_eq!(runs[0]["name"], "first");

    // A project-scoped query still shows each project's row in it.
    let scoped = query(json!({"session": [loser.id], "id": [run]})).await;
    let runs = scoped.body["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0]["session_id"], json!(loser.id));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn upserts_and_patches_change_every_field_they_name() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    let create = |name: &str| json!({"name": name});
    let post = |uri: &'static str, body: Value| {
        let router = router.clone();
        async move { send(&router, request(Method::POST, uri, key, Some(&body))).await }
    };
    let first = post("/langsmith/sessions", create("first")).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let second = post("/langsmith/sessions", create("second")).await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);

    let upserted = post(
        "/langsmith/sessions?upsert=true",
        json!({"name": "first", "extra": {"metadata": {"team": "b"}},
               "end_time": "2026-01-02T03:04:05Z"}),
    )
    .await;
    assert_eq!(upserted.status, StatusCode::OK, "{}", upserted.body);
    assert_eq!(upserted.body["id"], first.body["id"]);
    assert_eq!(upserted.body["extra"]["metadata"]["team"], "b");
    assert!(
        upserted.body["end_time"]
            .as_str()
            .unwrap()
            .starts_with("2026-01-02T03:04:05")
    );

    // Only a taken name upserts: a taken id stays a conflict.
    let taken = post(
        "/langsmith/sessions?upsert=true",
        json!({"id": first.body["id"], "name": "second"}),
    )
    .await;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);

    let id = first.body["id"].as_str().unwrap();
    let patched = send(
        &router,
        request(
            Method::PATCH,
            &format!("/langsmith/sessions/{id}"),
            key,
            Some(&json!({"description": "patched"})),
        ),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    assert_eq!(patched.body["description"], "patched");
    f.drop().await;
}
