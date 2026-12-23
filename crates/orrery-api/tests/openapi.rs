//! `OpenAPI` conformance of the orrery API (ADR 0010): every response the
//! router serves for an operation of `api/openapi.yaml` must be one the
//! document declares for it, and its JSON body must validate against the
//! declared schema (JSON Schema 2020-12, formats checked, and no property
//! the schema does not name). Statuses the document does not list per
//! operation are allowed only from its conventions (a malformed request,
//! oversized or non-JSON bodies, overload, unimplemented endpoints,
//! server and dependency failures), with an `Error` body.
//!
//! The scenario drives every implemented operation to a success and to
//! its common failures, and every other operation to its 501, against
//! real ClickHouse and Postgres, so code and contract cannot drift.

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

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use axum::Router;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use orrery_ingest::testing::{Multipart, otlp};
use serde_json::{Value, json};
use support::{Answer, Child, Fixture, ago, child_run, ended, request, root_run, send, usage};

/// Statuses any operation may answer with an `Error` body, besides the
/// ones it declares (the conventions of `info.description`).
const CONVENTIONAL: [u16; 7] = [400, 413, 415, 429, 500, 501, 503];

/// The document, with object schemas made strict for validation.
struct Contract {
    document: Value,
    components: Value,
    validators: Mutex<HashMap<String, std::sync::Arc<jsonschema::Validator>>>,
}

/// The schema names that are members of an `allOf`; they get an open copy
/// (`<name>__open`) for that use, since a strict member would refuse the
/// other members' properties.
fn all_of_members(node: &Value, members: &mut BTreeSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::Array(branches)) = map.get("allOf") {
                for branch in branches {
                    if let Some(name) = branch["$ref"]
                        .as_str()
                        .and_then(|r| r.strip_prefix("#/components/schemas/"))
                    {
                        members.insert(name.to_owned());
                    }
                }
            }
            map.values().for_each(|v| all_of_members(v, members));
        }
        Value::Array(items) => items.iter().for_each(|v| all_of_members(v, members)),
        _ => {}
    }
}

/// Adds `unevaluatedProperties: false` to every object schema that names
/// its properties (and to every `allOf`), except the top of an `allOf`
/// branch; points `allOf` references at the open copies.
fn make_strict(node: &mut Value, branch: bool) {
    let Value::Object(map) = node else {
        if let Value::Array(items) = node {
            for item in items {
                make_strict(item, false);
            }
        }
        return;
    };
    let declares =
        map.contains_key("additionalProperties") || map.contains_key("unevaluatedProperties");
    if !branch && !declares && (map.contains_key("properties") || map.contains_key("allOf")) {
        map.insert("unevaluatedProperties".to_owned(), Value::Bool(false));
    }
    if let Some(Value::Array(branches)) = map.get_mut("allOf") {
        for member in branches.iter_mut() {
            if let Some(reference) = member.get_mut("$ref")
                && let Some(text) = reference.as_str()
                && text.starts_with("#/components/schemas/")
            {
                *reference = Value::from(format!("{text}__open"));
            }
            make_strict(member, true);
        }
    }
    for (key, child) in map.iter_mut() {
        match key.as_str() {
            "properties" => {
                if let Value::Object(properties) = child {
                    for property in properties.values_mut() {
                        make_strict(property, false);
                    }
                }
            }
            "items" | "additionalProperties" | "oneOf" | "anyOf" => make_strict(child, false),
            // allOf members were handled above; other keywords hold no
            // object schemas.
            _ => {}
        }
    }
}

impl Contract {
    fn load() -> Self {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/openapi.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        let document: Value = serde_norway::from_str(&text).unwrap();
        let mut components = document["components"].clone();
        let mut members = BTreeSet::new();
        all_of_members(&components, &mut members);
        let schemas = components["schemas"].as_object_mut().unwrap();
        let open: Vec<(String, Value)> = members
            .iter()
            .map(|name| (format!("{name}__open"), schemas[name].clone()))
            .collect();
        for schema in schemas.values_mut() {
            make_strict(schema, false);
        }
        for (name, mut schema) in open {
            make_strict(&mut schema, true);
            schemas.insert(name, schema);
        }
        Self {
            document,
            components,
            validators: Mutex::new(HashMap::new()),
        }
    }

    fn resolve<'a>(&'a self, node: &'a Value) -> &'a Value {
        match node["$ref"].as_str() {
            Some(reference) => self
                .document
                .pointer(reference.trim_start_matches('#'))
                .unwrap_or_else(|| panic!("unresolved {reference}")),
            None => node,
        }
    }

    fn operation(&self, method: &Method, path: &str) -> &Value {
        let operation = &self.document["paths"][path][method.as_str().to_lowercase()];
        assert!(
            operation.is_object(),
            "{method} {path} is not in api/openapi.yaml"
        );
        operation
    }

    fn validator(&self, key: &str, schema: &Value) -> std::sync::Arc<jsonschema::Validator> {
        let mut cache = self.validators.lock().unwrap();
        cache
            .entry(key.to_owned())
            .or_insert_with(|| {
                let mut schema = schema.clone();
                make_strict(&mut schema, false);
                let root = json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "components": self.components,
                    "allOf": [schema],
                });
                std::sync::Arc::new(
                    jsonschema::options()
                        .should_validate_formats(true)
                        .build(&root)
                        .unwrap_or_else(|e| panic!("{key}: {e}")),
                )
            })
            .clone()
    }

    fn validate(&self, key: &str, schema: &Value, body: &Value) -> Result<(), String> {
        let validator = self.validator(key, schema);
        let errors: Vec<String> = validator
            .iter_errors(body)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// Checks one answer of `method path` against the document.
    fn check(&self, method: &Method, path: &str, answer: &Answer) -> Result<(), String> {
        let operation = self.operation(method, path);
        let status = answer.status.as_u16();
        let key = format!("{method} {path} {status}");
        let declared = operation["responses"].get(status.to_string());
        let Some(declared) = declared else {
            if !CONVENTIONAL.contains(&status) {
                return Err(format!("{status} is not declared"));
            }
            let error = json!({"$ref": "#/components/schemas/Error"});
            return self.validate("Error", &error, &answer.body);
        };
        let response = self.resolve(declared);
        let Some(content) = response.get("content") else {
            return if answer.bytes.is_empty() {
                Ok(())
            } else {
                Err("the declared response has no body".to_owned())
            };
        };
        let Some(json_content) = content.get("application/json") else {
            // A binary download (attachments): no schema to check.
            return Ok(());
        };
        let content_type = answer
            .headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if !content_type.starts_with("application/json") {
            return Err(format!("content type {content_type:?} is not JSON"));
        }
        let body: Value = serde_json::from_slice(&answer.bytes)
            .map_err(|e| format!("the body is not JSON: {e}"))?;
        self.validate(&key, &json_content["schema"], &body)
    }
}

/// Sends requests through the router and checks every answer.
struct Recorder {
    contract: Contract,
    router: Router,
    seen: Mutex<BTreeMap<String, BTreeSet<u16>>>,
}

impl Recorder {
    /// `method` on `uri`, an instance of the operation path `path`.
    async fn call(
        &self,
        method: Method,
        path: &str,
        uri: &str,
        body: Option<&Value>,
        key: Option<&str>,
    ) -> Answer {
        let full = format!("{}{uri}", orrery_api::v1::PREFIX);
        let answer = send(&self.router, request(method.clone(), &full, key, body)).await;
        if let Err(problem) = self.contract.check(&method, path, &answer) {
            panic!(
                "{method} {uri} answered {}: {problem}\n{}",
                answer.status, answer.body
            );
        }
        self.seen
            .lock()
            .unwrap()
            .entry(format!("{method} {path}"))
            .or_default()
            .insert(answer.status.as_u16());
        answer
    }

    async fn ok(&self, method: Method, path: &str, uri: &str, body: Option<&Value>) -> Value {
        let answer = self.call(method.clone(), path, uri, body, None).await;
        assert!(
            answer.status.is_success(),
            "{method} {uri}: {} {}",
            answer.status,
            answer.body
        );
        answer.body
    }

    async fn status(
        &self,
        method: Method,
        path: &str,
        uri: &str,
        body: Option<&Value>,
    ) -> StatusCode {
        self.call(method, path, uri, body, None).await.status
    }
}

/// Ingests the runs the scenario reads: two LangSmith traces with threads,
/// usage, an error and an offloaded output, a run with an attachment, and
/// an OTLP span with a link. Returns (root, child, attached run, OTLP run).
async fn ingest(f: &Fixture, router: &Router) -> (RunId, RunId, RunId, RunId) {
    let mut posts = Vec::new();
    let (root, child) = (RunId::new_v7(), RunId::new_v7());
    let start = ago(120);
    let mut root_create = root_run(root, start, "contract", "agent", "chain");
    root_create["extra"] = json!({"metadata": {"thread_id": "t-1", "user": "u"}});
    root_create["tags"] = json!(["a"]);
    let order = root_create["dotted_order"].as_str().unwrap().to_owned();
    let child_create = child_run(
        &Child {
            id: child,
            trace: root,
            parent: root,
            parent_order: &order,
            start: start.saturating_add_micros(10),
        },
        "contract",
        "llm",
        "llm",
    );
    let mut outputs = usage(3, 4);
    outputs["text"] = json!("y".repeat(70_000));
    posts.push(ended(child_create, 50, &outputs, None));
    posts.push(ended(root_create, 100, &json!({"ok": 1}), Some("broke")));
    let second = RunId::new_v7();
    let mut second_create = root_run(second, ago(60), "contract", "agent", "chain");
    second_create["extra"] = json!({"metadata": {"thread_id": "t-1"}});
    posts.push(second_create);
    f.ingest_batch(router, &json!({ "post": posts })).await;

    let attached = RunId::new_v7();
    let multipart = Multipart::new()
        .json(
            &format!("post.{attached}"),
            &root_run(attached, ago(50), "contract", "files", "tool"),
        )
        .part(&format!("attachment.{attached}.notes"), "text/plain", b"hi");
    let request = axum::http::Request::post("/langsmith/runs/multipart")
        .header("x-api-key", &f.key)
        .header("content-type", multipart.content_type())
        .body(axum::body::Body::from(multipart.finish()))
        .unwrap();
    assert_eq!(send(router, request).await.status, StatusCode::ACCEPTED);

    let (trace, span) = (otlp::trace_id(), otlp::span_id());
    let mut exported = otlp::span(
        trace,
        span,
        None,
        "chat m",
        ago(40),
        Some(ago(39)),
        otlp::attributes(&[
            ("gen_ai.operation.name", json!("chat")),
            ("gen_ai.request.model", json!("m")),
        ]),
    );
    exported.links = vec![otlp::Link {
        trace_id: bytes::Bytes::copy_from_slice(&otlp::trace_id()),
        span_id: bytes::Bytes::copy_from_slice(&otlp::span_id()),
        ..otlp::Link::default()
    }];
    support::export_otlp(
        router,
        &f.key,
        "contract",
        &otlp::request(Vec::new(), vec![exported]),
    )
    .await;
    // A span whose parent was never delivered: a rootless trace, and a turn
    // of its own thread.
    let (orphan_trace, orphan) = (otlp::trace_id(), otlp::span_id());
    support::export_otlp(
        router,
        &f.key,
        "contract",
        &otlp::request(
            Vec::new(),
            vec![otlp::span(
                orphan_trace,
                orphan,
                Some(otlp::span_id()),
                "tool",
                ago(30),
                Some(ago(29)),
                otlp::attributes(&[("session.id", json!("t-rootless"))]),
            )],
        ),
    )
    .await;
    (root, child, attached, otlp::run_id(trace, span))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_response_matches_the_contract() {
    let f = Fixture::local().await;
    let router = orrery_api::router(
        f.state(orrery_api::ApiConfig::default())
            .with_byok(support::local_byok()),
    );
    let (root, child, attached, otlp_run) = ingest(&f, &router).await;
    let r = Recorder {
        contract: Contract::load(),
        router: router.clone(),
        seen: Mutex::new(BTreeMap::new()),
    };
    let (get, post, patch, delete) = (Method::GET, Method::POST, Method::PATCH, Method::DELETE);
    let put = Method::PUT;
    let missing = uuid::Uuid::now_v7().to_string();

    // Workspaces.
    r.ok(get.clone(), "/workspaces", "/workspaces", None).await;
    let created = r
        .ok(
            post.clone(),
            "/workspaces",
            "/workspaces",
            Some(&json!({"name": "contract"})),
        )
        .await;
    let workspace = created["id"].as_str().unwrap().to_owned();
    let route = "/workspaces/{workspace_id}";
    assert_eq!(
        r.status(
            post.clone(),
            "/workspaces",
            "/workspaces",
            Some(&json!({"name": "contract"}))
        )
        .await,
        StatusCode::CONFLICT
    );
    r.ok(
        get.clone(),
        route,
        &format!("/workspaces/{workspace}"),
        None,
    )
    .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/workspaces/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    r.ok(
        patch.clone(),
        route,
        &format!("/workspaces/{workspace}"),
        Some(&json!({"name": "contract 2"})),
    )
    .await;
    for (body, status) in [
        (json!({"name": "default"}), StatusCode::CONFLICT),
        (json!({"name": ""}), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            r.status(
                patch.clone(),
                route,
                &format!("/workspaces/{workspace}"),
                Some(&body)
            )
            .await,
            status
        );
    }

    // Projects.
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "contract")
            .await
            .unwrap()
            .unwrap()
            .id
            .to_string();
    r.ok(get.clone(), "/projects", "/projects?limit=2", None)
        .await;
    assert_eq!(
        r.status(get.clone(), "/projects", "/projects?kind=x", None)
            .await,
        StatusCode::BAD_REQUEST
    );
    let other = r
        .ok(
            post.clone(),
            "/projects",
            "/projects",
            Some(&json!({"name": "scratch", "metadata": {"k": 1}, "heartbeat_ttl_seconds": 30})),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (body, status) in [
        (json!({"name": "scratch"}), StatusCode::CONFLICT),
        (json!({"name": 1}), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            r.status(post.clone(), "/projects", "/projects", Some(&body))
                .await,
            status
        );
    }
    let route = "/projects/{project_id}";
    r.ok(get.clone(), route, &format!("/projects/{project}"), None)
        .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/projects/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    r.ok(
        patch.clone(),
        route,
        &format!("/projects/{other}"),
        Some(&json!({"description": null, "end_time": "2026-10-27T00:00:00Z"})),
    )
    .await;
    assert_eq!(
        r.status(
            patch.clone(),
            route,
            &format!("/projects/{other}"),
            Some(&json!({"name": "contract"}))
        )
        .await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        r.status(delete.clone(), route, &format!("/projects/{other}"), None)
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(delete.clone(), route, &format!("/projects/{other}"), None)
            .await,
        StatusCode::NOT_FOUND
    );

    // Stats.
    let route = "/projects/{project_id}/stats";
    let range = format!(
        "from={}&to={}",
        ago(3_600).to_rfc3339(),
        ago(-3_600).to_rfc3339()
    );
    r.ok(
        get.clone(),
        route,
        &format!("/projects/{project}/stats?{range}&interval=15m"),
        None,
    )
    .await;
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/projects/{project}/stats"),
            None
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/projects/{missing}/stats?{range}"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // Runs.
    let time_range = json!({"from": ago(3_600).to_rfc3339(), "to": ago(-60).to_rfc3339()});
    let page = r
        .ok(
            post.clone(),
            "/runs/query",
            "/runs/query",
            Some(&json!({"project_ids": [project], "time_range": time_range, "limit": 3})),
        )
        .await;
    assert!(page["next_cursor"].is_string());
    r.ok(
        post.clone(),
        "/runs/query",
        "/runs/query",
        Some(&json!({
            "project_ids": [project], "time_range": time_range, "search": "agent",
            "filter": {"op": "or", "filters": [
                {"op": "exists", "field": "error"}, {"op": "has_tag", "tag": "a"}]},
            "sort": {"field": "latency_ms", "direction": "asc"}, "include_feedback_stats": false,
        })),
    )
    .await;
    assert_eq!(
        r.status(
            post.clone(),
            "/runs/query",
            "/runs/query",
            Some(&json!({"project_ids": [], "time_range": time_range}))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    let route = "/runs/{run_id}";
    for run in [root, child, attached, otlp_run] {
        r.ok(get.clone(), route, &format!("/runs/{run}"), None)
            .await;
    }
    r.ok(
        get.clone(),
        route,
        &format!("/runs/{child}?trace_id={root}"),
        None,
    )
    .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/runs/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    let route = "/runs/{run_id}/payloads/{field}";
    for (run, field) in [(child, "outputs"), (root, "error"), (root, "inputs")] {
        r.ok(
            get.clone(),
            route,
            &format!("/runs/{run}/payloads/{field}"),
            None,
        )
        .await;
    }
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/runs/{root}/payloads/serialized"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/runs/{run_id}/attachments/{name}";
    let answer = r
        .call(
            get.clone(),
            route,
            &format!("/runs/{attached}/attachments/notes"),
            None,
            None,
        )
        .await;
    assert_eq!(
        (answer.status, answer.bytes.as_slice()),
        (StatusCode::OK, &b"hi"[..])
    );
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/runs/{attached}/attachments/x"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // Traces and threads.
    let route = "/traces/query";
    let traces = r
        .ok(
            post.clone(),
            route,
            route,
            Some(&json!({"project_ids": [project], "time_range": time_range, "limit": 1})),
        )
        .await;
    assert_eq!(traces["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        r.status(
            post.clone(),
            route,
            route,
            Some(&json!({"project_ids": [], "time_range": time_range}))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    let route = "/traces/{trace_id}";
    r.ok(get.clone(), route, &format!("/traces/{root}"), None)
        .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/traces/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    let route = "/projects/{project_id}/threads/query";
    let threads = r
        .ok(
            post.clone(),
            route,
            &format!("/projects/{project}/threads/query"),
            Some(&json!({"time_range": time_range})),
        )
        .await;
    assert_eq!(threads["items"][0]["thread_id"], "t-rootless");
    assert_eq!(threads["items"][0]["rootless_turn_count"], 1);
    assert_eq!(threads["items"][1]["thread_id"], "t-1");
    assert_eq!(threads["items"][1]["turn_count"], 2);
    for (uri, body, status) in [
        (
            format!("/projects/{project}/threads/query"),
            json!({"time_range": {}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/projects/{missing}/threads/query"),
            json!({"time_range": time_range}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            r.status(post.clone(), route, &uri, Some(&body)).await,
            status
        );
    }
    let route = "/projects/{project_id}/threads/{thread_id}";
    r.ok(
        get.clone(),
        route,
        &format!("/projects/{project}/threads/t-1"),
        None,
    )
    .await;
    let rootless = r
        .ok(
            get.clone(),
            route,
            &format!("/projects/{project}/threads/t-rootless"),
            None,
        )
        .await;
    assert_eq!(rootless["rootless_traces"].as_array().unwrap().len(), 1);
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/projects/{project}/threads/none"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // API keys.
    r.ok(get.clone(), "/api-keys", "/api-keys", None).await;
    let key = r
        .ok(
            post.clone(),
            "/api-keys",
            "/api-keys",
            Some(&json!({"name": "contract", "expires_at": ago(-3_600).to_rfc3339()})),
        )
        .await;
    assert_eq!(
        r.status(
            post.clone(),
            "/api-keys",
            "/api-keys",
            Some(&json!({"name": ""}))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    let route = "/api-keys/{api_key_id}";
    let uri = format!("/api-keys/{}", key["id"].as_str().unwrap());
    assert_eq!(
        r.status(delete.clone(), route, &uri, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(delete.clone(), route, &format!("/api-keys/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    // A revoked key is 401 wherever it is presented.
    let revoked = key["key"].as_str().unwrap();
    let answer = r
        .call(
            get.clone(),
            "/workspaces",
            "/workspaces",
            None,
            Some(revoked),
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

    // Model prices: a workspace row among the seeded global ones.
    let created = r
        .ok(
            post.clone(),
            "/model-prices",
            "/model-prices",
            Some(&json!({
                "model_pattern": "^contract-model$", "provider": "acme",
                "input_usd_per_million": 0.15, "output_usd_per_million": 0.6,
                "input_price_details": {"cache_read": 0.075},
                "output_price_details": {"reasoning": 0.6},
                "valid_from": ago(60).to_rfc3339(), "priority": 3,
            })),
        )
        .await;
    assert_eq!(created["source"], "api");
    assert_eq!(created["input_price_details"]["cache_read"], 0.075);
    let page = r
        .ok(get.clone(), "/model-prices", "/model-prices?limit=2", None)
        .await;
    assert_eq!(page["items"][0]["id"], created["id"]);
    assert_eq!(page["items"][1]["workspace_id"], Value::Null);
    let next = page["next_cursor"].as_str().unwrap();
    r.ok(
        get.clone(),
        "/model-prices",
        &format!("/model-prices?cursor={next}"),
        None,
    )
    .await;
    for invalid in [
        json!({"model_pattern": "(", "input_usd_per_million": 1, "output_usd_per_million": 1}),
        json!({"model_pattern": "m", "input_usd_per_million": -1, "output_usd_per_million": 1}),
        json!({"model_pattern": "m"}),
    ] {
        assert_eq!(
            r.status(
                post.clone(),
                "/model-prices",
                "/model-prices",
                Some(&invalid)
            )
            .await,
            StatusCode::BAD_REQUEST,
            "{invalid}"
        );
    }

    // Feedback configs.
    let route = "/feedback-configs/{feedback_key}";
    let stored = r
        .ok(
            put.clone(),
            route,
            "/feedback-configs/verdict",
            Some(&json!({"config": {"type": "categorical", "categories": [
                {"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}]},
                "is_lower_score_better": false})),
        )
        .await;
    assert_eq!(stored["config"]["categories"][0]["label"], "Fail");
    r.ok(
        put.clone(),
        route,
        "/feedback-configs/notes",
        Some(&json!({"config": {"type": "freeform"}})),
    )
    .await;
    for body in [
        json!({"config": {"type": "categorical", "categories": [{"value": 1}]}}),
        json!({"config": {"type": "unknown"}}),
        json!({}),
    ] {
        assert_eq!(
            r.status(put.clone(), route, "/feedback-configs/bad", Some(&body))
                .await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    let configs = r
        .ok(get.clone(), "/feedback-configs", "/feedback-configs", None)
        .await;
    assert_eq!(configs["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        r.status(delete.clone(), route, "/feedback-configs/notes", None)
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(delete.clone(), route, "/feedback-configs/notes", None)
            .await,
        StatusCode::NOT_FOUND
    );

    // Feedback: on a run (setting its key's config), a thread, the
    // project; then reads, lists, a change and a delete.
    let created = r
        .ok(
            post.clone(),
            "/feedback",
            "/feedback",
            Some(&json!({
                "run_id": root, "trace_id": root, "key": "correctness", "score": 0.5,
                "value": "ok", "comment": "c", "correction": {"answer": 1},
                "source_type": "model", "source_run_id": child,
                "feedback_config": {"type": "continuous", "min": 0, "max": 1},
                "extra": {"error": false},
            })),
        )
        .await;
    assert_eq!(created["project_id"], project.as_str());
    assert_eq!(created["feedback_config"]["max"], 1.0);
    let feedback = created["id"].as_str().unwrap().to_owned();
    r.ok(
        post.clone(),
        "/feedback",
        "/feedback",
        Some(&json!({"project_id": project, "thread_id": "t-1", "key": "thread", "score": true})),
    )
    .await;
    r.ok(
        post.clone(),
        "/feedback",
        "/feedback",
        Some(&json!({"project_id": project, "key": "summary", "score": 1})),
    )
    .await;
    for (body, status) in [
        (
            json!({"run_id": root, "key": "correctness", "score": 2}),
            StatusCode::BAD_REQUEST,
        ),
        (json!({"key": "orphan"}), StatusCode::BAD_REQUEST),
        (
            json!({"project_id": missing, "key": "summary"}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            r.status(post.clone(), "/feedback", "/feedback", Some(&body))
                .await,
            status,
            "{body}"
        );
    }
    let page = r
        .ok(
            get.clone(),
            "/feedback",
            &format!("/feedback?project_id={project}&limit=2"),
            None,
        )
        .await;
    let next = page["next_cursor"].as_str().unwrap();
    let rest = r
        .ok(
            get.clone(),
            "/feedback",
            &format!("/feedback?project_id={project}&limit=2&cursor={next}"),
            None,
        )
        .await;
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    for query in [
        format!("run_id={root}&key=correctness&source_type=model"),
        format!("trace_id={root}"),
        format!("project_id={project}&thread_id=t-1"),
    ] {
        let found = r
            .ok(
                get.clone(),
                "/feedback",
                &format!("/feedback?{query}"),
                None,
            )
            .await;
        assert_eq!(found["items"].as_array().unwrap().len(), 1, "{query}");
    }
    assert_eq!(
        r.status(get.clone(), "/feedback", "/feedback?key=correctness", None)
            .await,
        StatusCode::BAD_REQUEST
    );
    let route = "/feedback/{feedback_id}";
    r.ok(get.clone(), route, &format!("/feedback/{feedback}"), None)
        .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/feedback/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    let changed = r
        .ok(
            patch.clone(),
            route,
            &format!("/feedback/{feedback}"),
            Some(&json!({"score": 1, "comment": null})),
        )
        .await;
    assert_eq!(changed["comment"], Value::Null);
    for (uri, body, status) in [
        (
            format!("/feedback/{feedback}"),
            json!({"score": 3}),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/feedback/{missing}"),
            json!({"score": 1}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            r.status(patch.clone(), route, &uri, Some(&body)).await,
            status
        );
    }
    assert_eq!(
        r.status(
            delete.clone(),
            route,
            &format!("/feedback/{feedback}"),
            None
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(
            delete.clone(),
            route,
            &format!("/feedback/{feedback}"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    datasets(&r, root, attached).await;
    annotations(&r, root).await;
    replays(&r, root, child).await;
    experiments(&f, &r).await;
    jobs(&f, &r).await;
    credentials(&f, &r).await;
    evaluators(&f, &r, root).await;

    // Every operation of a later milestone answers 501.
    for operation in orrery_api::v1::operations() {
        if operation.implemented {
            continue;
        }
        let uri = operation.path.replace(['{', '}'], "");
        let body = (operation.method != Method::GET && operation.method != Method::DELETE)
            .then(|| json!({}));
        let status = r
            .status(
                operation.method.clone(),
                operation.path,
                &uri,
                body.as_ref(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}");
    }

    // Redaction policy and trace deletion.
    let route = "/workspaces/{workspace_id}/redaction-policy";
    r.ok(
        get.clone(),
        route,
        &format!("/workspaces/{workspace}/redaction-policy"),
        None,
    )
    .await;
    r.ok(
        put.clone(),
        route,
        &format!("/workspaces/{workspace}/redaction-policy"),
        Some(&json!({"keep_keys": ["user.email"], "drop_keys": ["user.id"]})),
    )
    .await;
    let project = r
        .ok(
            post.clone(),
            "/projects",
            "/projects",
            Some(&json!({"name": "to-delete"})),
        )
        .await;
    let deleted = r
        .ok(
            post.clone(),
            "/traces/delete",
            "/traces/delete",
            Some(&json!({"project_id": project["id"], "trace_ids": [uuid::Uuid::now_v7().to_string()]})),
        )
        .await;
    let route = "/trace-deletions/{deletion_id}";
    r.ok(
        get.clone(),
        route,
        &format!("/trace-deletions/{}", deleted["id"].as_str().unwrap()),
        None,
    )
    .await;

    // Every implemented operation answered at least one success.
    let seen = r.seen.lock().unwrap().clone();
    for operation in orrery_api::v1::operations() {
        let name = format!("{} {}", operation.method, operation.path);
        let statuses = seen
            .get(&name)
            .unwrap_or_else(|| panic!("{name} was not exercised"));
        if operation.implemented {
            assert!(
                statuses.iter().any(|s| (200..300).contains(s)),
                "{name} never succeeded: {statuses:?}"
            );
        }
    }
    documented_successes_and_conflicts_were_answered(&r.contract, &seen);
    f.drop().await;
}

/// The conflicts this scenario builds no state for; they are listed with
/// their owners in `python/security/test_contract_statuses.py`.
const CONFLICTS_NOT_BUILT: [&str; 7] = [
    "DELETE /provider-credentials/{credential_id}",
    "PATCH /provider-credentials/{credential_id}",
    "POST /annotation-queues",
    "POST /experiments",
    "POST /model-prices",
    "PUT /annotation-queues/{queue_id}",
    "PUT /evaluators/{evaluator_id}",
];

/// Refusals only this scenario reaches: the body names an absent reference
/// or a job key is required. The Python status generator counts on them.
const REFUSALS_ANSWERED: [(&str, u16); 9] = [
    ("GET /projects/{project_id}/stats", 400),
    ("POST /evaluator-rules", 404),
    ("POST /evaluators", 404),
    ("POST /evaluators/test", 404),
    ("POST /experiments", 404),
    ("POST /experiments/compare", 404),
    ("POST /feedback", 404),
    ("POST /replays", 404),
    ("POST /worker/llm/chat/completions", 403),
];

/// FAM-001's half that needs state: every documented 2xx and 409 of every
/// operation was answered by a real scenario, not just one per operation.
fn documented_successes_and_conflicts_were_answered(
    contract: &Contract,
    seen: &BTreeMap<String, BTreeSet<u16>>,
) {
    for (name, code) in REFUSALS_ANSWERED {
        assert!(
            seen.get(name).is_some_and(|set| set.contains(&code)),
            "{name} never answered its documented {code}"
        );
    }
    let paths = contract.document["paths"].as_object().unwrap();
    for (path, item) in paths {
        for (method, operation) in item.as_object().unwrap() {
            let Some(responses) = operation.get("responses").and_then(Value::as_object) else {
                continue;
            };
            let name = format!("{} {path}", method.to_uppercase());
            for status in responses.keys() {
                let code: u16 = status.parse().unwrap();
                let conflict = code == 409 && !CONFLICTS_NOT_BUILT.contains(&name.as_str());
                if (200..300).contains(&code) || conflict {
                    assert!(
                        seen.get(&name).is_some_and(|set| set.contains(&code)),
                        "{name} never answered its documented {code}"
                    );
                }
            }
        }
    }
}

/// Edited steps that an agent is run again from.
async fn replays(r: &Recorder, trace: RunId, step: RunId) {
    let (get, post, delete) = (Method::GET, Method::POST, Method::DELETE);
    let body = json!({"trace_id": trace, "run_id": step, "outputs": {"answer": "mine"}});
    let replay = r
        .ok(post.clone(), "/replays", "/replays", Some(&body))
        .await;
    let body = json!({"trace_id": trace, "run_id": trace, "inputs": {"question": "mine"}});
    r.ok(post.clone(), "/replays", "/replays", Some(&body))
        .await;
    for (body, expected) in [
        (
            json!({"trace_id": trace, "run_id": step}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"trace_id": trace, "run_id": RunId::new_v7(), "outputs": {}}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let status = r
            .status(post.clone(), "/replays", "/replays", Some(&body))
            .await;
        assert_eq!(status, expected, "{body}");
    }
    let uri = format!("/replays?trace_id={trace}&limit=1");
    let page = r.ok(get.clone(), "/replays", &uri, None).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert!(page["next_cursor"].is_string());

    let route = "/replays/{replay_id}";
    let uri = format!("/replays/{}", replay["id"].as_str().unwrap());
    assert_eq!(r.ok(get.clone(), route, &uri, None).await, replay);
    r.ok(delete.clone(), route, &uri, None).await;
    for method in [get, delete] {
        let status = r.status(method, route, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

/// The worker API and the jobs endpoints: a worker token leases, extends,
/// completes and fails jobs that orrery enqueued; users read, retry and
/// cancel them.
async fn jobs(f: &Fixture, r: &Recorder) {
    let (get, post) = (Method::GET, Method::POST);
    let queue = orrery_queue::JobQueue::new(
        f.pg.meta.pool().clone(),
        orrery_queue::QueueConfig::default(),
    );
    let kind = orrery_core::job::JobKind::new("credential_check").unwrap();
    let jobs: Vec<orrery_queue::NewJob> = ["contract-1", "contract-2", "contract-3"]
        .into_iter()
        .map(|key| orrery_queue::NewJob::new(kind.clone(), key))
        .collect();
    queue.enqueue(&f.scope, &jobs).await.unwrap();
    let token = f.pg.meta.worker_tokens().create("contract").await.unwrap();
    let token = token.token.expose().clone();
    let token = Some(token.as_str());

    let lease = "/worker/jobs/lease";
    let body = json!({"worker_id": "w1", "kinds": ["credential_check"], "max_jobs": 2,
                      "wait_seconds": 0});
    let leased = r.call(post.clone(), lease, lease, Some(&body), token).await;
    assert_eq!(leased.status, StatusCode::OK, "{}", leased.body);
    let leased = leased.body["jobs"].as_array().unwrap().clone();
    assert_eq!(leased.len(), 2);
    // An API key is not a worker token.
    let refused = r
        .call(post.clone(), lease, lease, Some(&body), Some(&f.key))
        .await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    let bad = json!({"worker_id": "w 1", "kinds": ["credential_check"]});
    assert_eq!(
        r.call(post.clone(), lease, lease, Some(&bad), token)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    let (first, second) = (&leased[0], &leased[1]);
    let id = |job: &Value| job["id"].as_str().unwrap().to_owned();
    let lease_of = |job: &Value| json!({"worker_id": "w1", "attempt": job["attempts"]});
    let route = "/worker/jobs/{job_id}/heartbeat";
    let uri = format!("/worker/jobs/{}/heartbeat", id(first));
    let answer = r
        .call(post.clone(), route, &uri, Some(&lease_of(first)), token)
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let stale = json!({"worker_id": "w2", "attempt": 1});
    assert_eq!(
        r.call(post.clone(), route, &uri, Some(&stale), token)
            .await
            .status,
        StatusCode::CONFLICT
    );
    let missing = format!("/worker/jobs/{}/heartbeat", uuid::Uuid::now_v7());
    assert_eq!(
        r.call(post.clone(), route, &missing, Some(&lease_of(first)), token)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let route = "/worker/jobs/{job_id}/complete";
    let uri = format!("/worker/jobs/{}/complete", id(first));
    let mut done = lease_of(first);
    done["result"] = json!({"ok": true, "model": "m", "latency_ms": 12.5});
    let answer = r.call(post.clone(), route, &uri, Some(&done), token).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["status"], "succeeded");
    assert_eq!(
        r.call(post.clone(), route, &uri, Some(&done), token)
            .await
            .status,
        StatusCode::CONFLICT
    );

    let route = "/worker/jobs/{job_id}/fail";
    let uri = format!("/worker/jobs/{}/fail", id(second));
    let mut failed = lease_of(second);
    failed["error"] = json!("the provider refused the request");
    failed["retryable"] = json!(false);
    let answer = r
        .call(post.clone(), route, &uri, Some(&failed), token)
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["status"], "failed");
    assert_eq!(
        r.call(post.clone(), route, &uri, Some(&failed), token)
            .await
            .status,
        StatusCode::CONFLICT
    );

    r.ok(
        get.clone(),
        "/jobs",
        "/jobs?status=failed&kind=credential_check",
        None,
    )
    .await;
    let page = r.ok(get.clone(), "/jobs", "/jobs?limit=1", None).await;
    assert!(page["next_cursor"].is_string());
    assert_eq!(
        r.status(get.clone(), "/jobs", "/jobs?status=done", None)
            .await,
        StatusCode::BAD_REQUEST
    );
    let route = "/jobs/{job_id}";
    r.ok(get.clone(), route, &format!("/jobs/{}", id(first)), None)
        .await;
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/jobs/{}", uuid::Uuid::now_v7()),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/jobs/{job_id}/retry";
    r.ok(
        post.clone(),
        route,
        &format!("/jobs/{}/retry", id(second)),
        None,
    )
    .await;
    assert_eq!(
        r.status(
            post.clone(),
            route,
            &format!("/jobs/{}/retry", id(first)),
            None
        )
        .await,
        StatusCode::CONFLICT
    );
    let route = "/jobs/{job_id}/cancel";
    r.ok(
        post.clone(),
        route,
        &format!("/jobs/{}/cancel", id(second)),
        None,
    )
    .await;
    assert_eq!(
        r.status(
            post.clone(),
            route,
            &format!("/jobs/{}/cancel", id(first)),
            None
        )
        .await,
        StatusCode::CONFLICT
    );
}

/// Provider credentials and the LLM proxy, against a local fake provider.
async fn credentials(f: &Fixture, r: &Recorder) {
    let (get, post, patch, delete) = (Method::GET, Method::POST, Method::PATCH, Method::DELETE);
    let addr = support::fake_provider().await;
    let route = "/provider-credentials";
    let body = json!({"name": "fake", "base_url": format!("http://{addr}/v1"),
                      "default_model": "fake/model", "requests_per_minute": 60,
                      "tokens_per_minute": 10_000, "api_key": "sk-contract"});
    let created = r.ok(post.clone(), route, route, Some(&body)).await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.status(post.clone(), route, route, Some(&body)).await,
        StatusCode::CONFLICT
    );
    let mut bad = body.clone();
    bad["base_url"] = json!("http://example.com/v1");
    assert_eq!(
        r.status(post.clone(), route, route, Some(&bad)).await,
        StatusCode::BAD_REQUEST
    );
    r.ok(get.clone(), route, route, None).await;
    let route = "/provider-credentials/{credential_id}";
    let uri = format!("/provider-credentials/{id}");
    r.ok(get.clone(), route, &uri, None).await;
    let missing = format!("/provider-credentials/{}", uuid::Uuid::now_v7());
    assert_eq!(
        r.status(get.clone(), route, &missing, None).await,
        StatusCode::NOT_FOUND
    );
    r.ok(
        patch.clone(),
        route,
        &uri,
        Some(&json!({"name": "fake 2", "requests_per_minute": null})),
    )
    .await;
    let test = "/provider-credentials/{credential_id}/test";
    let tested = r
        .ok(post.clone(), test, &format!("{uri}/test"), Some(&json!({})))
        .await;
    assert_eq!(tested["ok"], true, "{tested}");
    let queued = r
        .call(
            post.clone(),
            test,
            &format!("{uri}/test"),
            Some(&json!({"through_worker": true})),
            None,
        )
        .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED, "{}", queued.body);
    let chat = "/provider-credentials/{credential_id}/chat";
    let asked = json!({"messages": [{"role": "user", "content": "OK"}], "max_tokens": 16});
    let answered = r
        .ok(post.clone(), chat, &format!("{uri}/chat"), Some(&asked))
        .await;
    assert_eq!(answered["ok"], true, "{answered}");
    assert_eq!(
        r.status(
            post.clone(),
            chat,
            &format!("{uri}/chat"),
            Some(&json!({"messages": []}))
        )
        .await,
        StatusCode::BAD_REQUEST
    );

    // The proxy, with the check's job key.
    let token = f.pg.meta.worker_tokens().create("proxy").await.unwrap();
    let token = token.token.expose().clone();
    let lease = "/worker/jobs/lease";
    let leased = r
        .call(
            post.clone(),
            lease,
            lease,
            Some(
                &json!({"worker_id": "w", "kinds": ["credential_check"], "max_jobs": 32,
                         "wait_seconds": 0}),
            ),
            Some(&token),
        )
        .await;
    let key = leased.body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["payload"]["credential_id"] == json!(id))
        .unwrap()["job_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let proxy = "/worker/llm/chat/completions";
    let message = json!({"messages": [{"role": "user", "content": "Reply with the word OK."}]});
    let answer = r
        .call(post.clone(), proxy, proxy, Some(&message), Some(&key))
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let mut other = message.clone();
    other["model"] = json!("other/model");
    let answer = r
        .call(post.clone(), proxy, proxy, Some(&other), Some(&key))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let answer = r
        .call(post.clone(), proxy, proxy, Some(&message), Some(&f.key))
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);

    // A credential the check's job no longer holds can go.
    let second = r
        .ok(
            post.clone(),
            "/provider-credentials",
            "/provider-credentials",
            Some(&json!({"name": "spare", "base_url": "https://example.com/v1", "api_key": "k"})),
        )
        .await;
    let spare = format!("/provider-credentials/{}", second["id"].as_str().unwrap());
    for status in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        assert_eq!(r.status(delete.clone(), route, &spare, None).await, status);
    }
}

/// Sends a LangSmith request (setup the contract does not cover).
async fn langsmith(f: &Fixture, router: &Router, method: Method, uri: &str, body: &Value) -> Value {
    let answer = send(router, request(method, uri, Some(&f.key), Some(body))).await;
    assert!(answer.status.is_success(), "{uri}: {}", answer.body);
    answer.body
}

/// The experiment operations: an SDK-made experiment with runs, feedback
/// and a summary score, listed, read and compared, and common failures.
async fn experiments(f: &Fixture, r: &Recorder) {
    let (get, post) = (Method::GET, Method::POST);
    let router = &r.router;
    let dataset = langsmith(
        f,
        router,
        post.clone(),
        "/langsmith/datasets",
        &json!({"name": "contract-experiments"}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let examples = langsmith(
        f,
        router,
        post.clone(),
        "/langsmith/examples/bulk",
        &json!([{"dataset_id": dataset, "inputs": {"q": 1}, "outputs": {"a": 1}},
                {"dataset_id": dataset, "inputs": {"q": 2}}]),
    )
    .await;
    let mut experiment_ids = Vec::new();
    for name in ["contract-exp-1", "contract-exp-2"] {
        let id = uuid::Uuid::new_v4().to_string();
        langsmith(
            f,
            router,
            post.clone(),
            "/langsmith/sessions",
            &json!({"name": name, "id": id, "reference_dataset_id": dataset,
                    "num_repetitions": 1, "evaluator_keys": ["correct"]}),
        )
        .await;
        experiment_ids.push(id);
    }
    let mut posts = Vec::new();
    let mut roots = Vec::new();
    for (i, example) in examples.as_array().unwrap().iter().enumerate() {
        let run = RunId::new_v7();
        let project = if i == 0 {
            "contract-exp-1"
        } else {
            "contract-exp-2"
        };
        let mut create = root_run(run, ago(30), project, "target", "chain");
        create["reference_example_id"] = example["id"].clone();
        posts.push(ended(create, 20, &json!({"answer": i}), None));
        roots.push(run);
    }
    f.ingest_batch(router, &json!({"post": posts})).await;
    langsmith(
        f,
        router,
        post.clone(),
        "/langsmith/feedback",
        &json!({"id": uuid::Uuid::new_v4().to_string(), "run_id": roots[0].to_string(),
                "trace_id": roots[0].to_string(), "key": "correct", "score": true,
                "comment": "c", "value": "yes",
                "feedback_source": {"type": "model",
                    "metadata": {"__run": {"run_id": RunId::new_v7().to_string()}}}}),
    )
    .await;
    langsmith(
        f,
        router,
        post.clone(),
        "/langsmith/feedback",
        &json!({"id": uuid::Uuid::new_v4().to_string(), "run_id": null,
                "session_id": experiment_ids[0], "key": "accuracy", "score": 1}),
    )
    .await;

    let missing = uuid::Uuid::now_v7().to_string();
    r.ok(get.clone(), "/experiments", "/experiments", None)
        .await;
    let page = r
        .ok(
            get.clone(),
            "/experiments",
            &format!("/experiments?dataset_id={dataset}&limit=1"),
            None,
        )
        .await;
    let next = page["next_cursor"].as_str().unwrap().to_owned();
    r.ok(
        get.clone(),
        "/experiments",
        &format!("/experiments?dataset_id={dataset}&limit=1&cursor={next}"),
        None,
    )
    .await;
    for bad in ["/experiments?limit=0", "/experiments?dataset_id=x"] {
        assert_eq!(
            r.status(get.clone(), "/experiments", bad, None).await,
            StatusCode::BAD_REQUEST
        );
    }
    let route = "/experiments/{experiment_id}";
    let one = r
        .ok(
            get.clone(),
            route,
            &format!("/experiments/{}", experiment_ids[0]),
            None,
        )
        .await;
    assert_eq!(one["aggregates"]["run_count"], 1);
    assert_eq!(
        r.status(get.clone(), route, &format!("/experiments/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );

    let route = "/experiments/compare";
    let compared = r
        .ok(
            post.clone(),
            route,
            route,
            Some(&json!({"experiment_ids": experiment_ids, "limit": 1})),
        )
        .await;
    assert_eq!(compared["rows"].as_array().unwrap().len(), 1);
    let next = compared["next_cursor"].as_str().unwrap().to_owned();
    r.ok(
        post.clone(),
        route,
        route,
        Some(&json!({"experiment_ids": experiment_ids, "cursor": next,
                     "feedback_keys": ["correct"]})),
    )
    .await;
    for (body, status) in [
        (json!({"experiment_ids": [missing]}), StatusCode::NOT_FOUND),
        (json!({"experiment_ids": []}), StatusCode::BAD_REQUEST),
        (
            json!({"experiment_ids": experiment_ids, "limit": 500}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            r.status(post.clone(), route, route, Some(&body)).await,
            status
        );
    }
    let credential = r.ok(post.clone(), "/provider-credentials", "/provider-credentials",
        Some(&json!({"name":"runner-contract", "base_url":"http://127.0.0.1:9/v1", "api_key":"sk-fake-runner"}))).await;
    let body = json!({"dataset_id":dataset, "dataset_version":1, "name":"contract-runner", "repetitions":2, "max_concurrency":1,
        "target":{"kind":"chat_completion", "provider_credential_id":credential["id"], "model":"fake", "messages":[{"role":"user","content":"{{inputs.q}}"}]}});
    let created = r
        .ok(post.clone(), "/experiments", "/experiments", Some(&body))
        .await;
    assert_eq!(created["runner"], "orrery");
    assert_eq!(created["progress"]["planned_runs"], 4);
    assert_eq!(created["progress"]["pending_runs"], 3);
    assert_eq!(created["progress"]["targets"]["queued"], 1);
    let id = created["id"].as_str().unwrap();
    r.ok(
        post.clone(),
        "/experiments/{experiment_id}/retry",
        &format!("/experiments/{id}/retry"),
        None,
    )
    .await;
    let cancelled = r
        .ok(
            post.clone(),
            "/experiments/{experiment_id}/cancel",
            &format!("/experiments/{id}/cancel"),
            None,
        )
        .await;
    assert_eq!(cancelled["progress"]["state"], "cancelled");
    assert_eq!(cancelled["progress"]["targets"]["cancelled"], 1);
    assert_eq!(cancelled["status"], "finished");
    assert_eq!(
        r.status(
            post.clone(),
            "/experiments/{experiment_id}/retry",
            &format!("/experiments/{id}/retry"),
            None
        )
        .await,
        StatusCode::CONFLICT
    );
    for action in ["retry", "cancel"] {
        let route = format!("/experiments/{{experiment_id}}/{action}");
        assert_eq!(
            r.status(
                post.clone(),
                &route,
                &format!("/experiments/{}/{action}", experiment_ids[0]),
                None
            )
            .await,
            StatusCode::CONFLICT
        );
        assert_eq!(
            r.status(
                post.clone(),
                &route,
                &format!("/experiments/{missing}/{action}"),
                None
            )
            .await,
            StatusCode::NOT_FOUND
        );
    }
    let compared = r
        .ok(
            post.clone(),
            "/experiments/compare",
            "/experiments/compare",
            Some(&json!({"experiment_ids":[id]})),
        )
        .await;
    assert_eq!(compared["experiments"][0]["runner"], "orrery");
    let mut invalid = body.clone();
    invalid["dataset_tag"] = json!("latest");
    assert_eq!(
        r.status(post.clone(), "/experiments", "/experiments", Some(&invalid))
            .await,
        StatusCode::BAD_REQUEST
    );
    invalid = body;
    invalid["target"]["provider_credential_id"] = json!(missing);
    assert_eq!(
        r.status(post, "/experiments", "/experiments", Some(&invalid))
            .await,
        StatusCode::NOT_FOUND
    );
}

/// `/api/v1` refuses an empty list of splits in `splits` and in the
/// `metadata.dataset_split` that stands in for it, and leaves the example
/// as it was; `splits` wins over that metadata, also when it is empty.
async fn empty_split_lists(r: &Recorder) {
    let (get, post, patch) = (Method::GET, Method::POST, Method::PATCH);
    let created = r
        .ok(
            post.clone(),
            "/datasets",
            "/datasets",
            Some(&json!({"name": "contract splits", "data_type": "kv"})),
        )
        .await;
    let dataset = created["id"].as_str().unwrap().to_owned();
    let route = "/datasets/{dataset_id}/examples";
    let uri = format!("/datasets/{dataset}/examples");
    let id = uuid::Uuid::now_v7();
    r.ok(
        post.clone(),
        route,
        &uri,
        Some(&json!({"examples": [{"id": id, "inputs": {}, "splits": ["train"]}]})),
    )
    .await;
    let empty = json!({"dataset_split": []});
    for example in [
        json!({"inputs": {}, "metadata": empty}),
        json!({"inputs": {}, "splits": null, "metadata": empty}),
    ] {
        let body = json!({"examples": [example]});
        assert_eq!(
            r.status(post.clone(), route, &uri, Some(&body)).await,
            StatusCode::BAD_REQUEST
        );
    }
    let one = "/datasets/{dataset_id}/examples/{example_id}";
    let example = format!("{uri}/{id}");
    for body in [
        json!({"metadata": empty}),
        json!({"splits": null}),
        json!({"splits": []}),
    ] {
        assert_eq!(
            r.status(patch.clone(), one, &example, Some(&body)).await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    let read = r.ok(get.clone(), one, &example, None).await;
    assert_eq!(
        (&read["splits"], &read["version"]),
        (&json!(["train"]), &json!(1))
    );

    let patched = r
        .ok(
            patch.clone(),
            one,
            &example,
            Some(&json!({"splits": ["dev"], "metadata": empty})),
        )
        .await;
    assert_eq!(patched["splits"], json!(["dev"]));
    assert_eq!(patched["metadata"], json!({}));
    let written = r
        .ok(
            post.clone(),
            route,
            &uri,
            Some(&json!({"examples": [{"inputs": {}, "splits": ["dev"], "metadata": empty}]})),
        )
        .await;
    let other = format!("{uri}/{}", written["example_ids"][0].as_str().unwrap());
    let read = r.ok(get.clone(), one, &other, None).await;
    assert_eq!(read["splits"], json!(["dev"]));
    assert_eq!(read["metadata"], json!({}));
}

/// The dataset and example operations: successes and common failures.
async fn datasets(r: &Recorder, root: RunId, attached: RunId) {
    let (get, post, patch, delete, put) = (
        Method::GET,
        Method::POST,
        Method::PATCH,
        Method::DELETE,
        Method::PUT,
    );
    let missing = uuid::Uuid::now_v7().to_string();
    let created = r
        .ok(
            post.clone(),
            "/datasets",
            "/datasets",
            Some(&json!({"name": "contract", "data_type": "kv",
                         "inputs_schema": {"type": "object"}, "metadata": {"m": 1}})),
        )
        .await;
    let dataset = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["latest_version"], 0);
    for (body, status) in [
        (json!({"name": "contract"}), StatusCode::CONFLICT),
        (json!({"name": ""}), StatusCode::BAD_REQUEST),
        (
            json!({"name": "x", "data_type": "table"}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            r.status(post.clone(), "/datasets", "/datasets", Some(&body))
                .await,
            status
        );
    }
    r.ok(
        post.clone(),
        "/datasets",
        "/datasets",
        Some(&json!({"name": "contract-2"})),
    )
    .await;
    let page = r
        .ok(get.clone(), "/datasets", "/datasets?limit=1", None)
        .await;
    let next = page["next_cursor"].as_str().unwrap().to_owned();
    r.ok(
        get.clone(),
        "/datasets",
        &format!("/datasets?limit=1&cursor={next}&name_contains=contract"),
        None,
    )
    .await;
    let route = "/datasets/{dataset_id}";
    r.ok(get.clone(), route, &format!("/datasets/{dataset}"), None)
        .await;
    assert_eq!(
        r.status(get.clone(), route, &format!("/datasets/{missing}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    r.ok(
        patch.clone(),
        route,
        &format!("/datasets/{dataset}"),
        Some(&json!({"description": "d", "outputs_schema": null})),
    )
    .await;
    assert_eq!(
        r.status(
            patch.clone(),
            route,
            &format!("/datasets/{dataset}"),
            Some(&json!({"name": "contract-2"}))
        )
        .await,
        StatusCode::CONFLICT
    );

    // Examples: a create, a create from runs, conflicts and lists.
    let route = "/datasets/{dataset_id}/examples";
    let (a, b) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let written = r
        .ok(
            post.clone(),
            route,
            &format!("/datasets/{dataset}/examples"),
            Some(&json!({"examples": [
                {"id": a, "inputs": {"q": 1}, "outputs": {"a": 1}, "splits": ["train"],
                 "metadata": {"k": "v"}},
                {"id": b, "inputs": {"q": 2}, "source_run_id": root},
            ]})),
        )
        .await;
    assert_eq!(written["version"], 1);
    for (uri, body, status) in [
        (
            format!("/datasets/{dataset}/examples"),
            json!({"examples": [{"id": a, "inputs": {}}]}),
            StatusCode::CONFLICT,
        ),
        (
            format!("/datasets/{dataset}/examples"),
            json!({"examples": []}),
            StatusCode::BAD_REQUEST,
        ),
        // `splits` has minItems 1.
        (
            format!("/datasets/{dataset}/examples"),
            json!({"examples": [{"inputs": {}, "splits": []}]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("/datasets/{missing}/examples"),
            json!({"examples": [{"inputs": {}}]}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            r.status(post.clone(), route, &uri, Some(&body)).await,
            status
        );
    }
    let route = "/datasets/{dataset_id}/examples/from-runs";
    let from_runs = r
        .ok(
            post.clone(),
            route,
            &format!("/datasets/{dataset}/examples/from-runs"),
            Some(&json!({"runs": [{"run_id": attached}], "splits": ["test"]})),
        )
        .await;
    let copied = from_runs["example_ids"][0].as_str().unwrap().to_owned();
    assert_eq!(
        r.status(
            post.clone(),
            route,
            &format!("/datasets/{dataset}/examples/from-runs"),
            Some(&json!({"runs": [{"run_id": missing}], "use_outputs_as_reference": false})),
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/datasets/{dataset_id}/examples";
    let listed = r
        .ok(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples?limit=2"),
            None,
        )
        .await;
    assert_eq!(listed["version"], 2);
    let next = listed["next_cursor"].as_str().unwrap().to_owned();
    r.ok(
        get.clone(),
        route,
        &format!("/datasets/{dataset}/examples?limit=2&cursor={next}"),
        None,
    )
    .await;
    let old = r
        .ok(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples?version=1&split=train"),
            None,
        )
        .await;
    assert_eq!(old["items"].as_array().unwrap().len(), 1);
    // `base` selects an example that named no split.
    let default = r
        .ok(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples?version=1&split=base"),
            None,
        )
        .await;
    assert_eq!(default["items"][0]["id"], json!(b));
    assert_eq!(default["items"].as_array().unwrap().len(), 1);
    for (query, status) in [
        ("tag=nope", StatusCode::NOT_FOUND),
        ("tag=a&version=1", StatusCode::BAD_REQUEST),
        ("as_of=yesterday", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            r.status(
                get.clone(),
                route,
                &format!("/datasets/{dataset}/examples?{query}"),
                None
            )
            .await,
            status,
            "{query}"
        );
    }

    // One example: read, patch, its attachment, delete.
    let route = "/datasets/{dataset_id}/examples/{example_id}";
    let read = r
        .ok(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{a}?version=1"),
            None,
        )
        .await;
    assert_eq!(read["splits"], json!(["train"]));
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{missing}"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let patched = r
        .ok(
            patch.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{a}"),
            Some(&json!({"outputs": null, "splits": ["dev"]})),
        )
        .await;
    assert_eq!(patched["version"], 3);
    assert_eq!(patched["outputs"], Value::Null);
    assert_eq!(
        r.status(
            patch.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{missing}"),
            Some(&json!({"inputs": {}}))
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/datasets/{dataset_id}/examples/{example_id}/attachments/{name}";
    let file = r
        .call(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{copied}/attachments/notes"),
            None,
            None,
        )
        .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.bytes, b"hi");
    assert_eq!(
        r.status(
            get.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{copied}/attachments/other"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/datasets/{dataset_id}/examples/{example_id}";
    assert_eq!(
        r.status(
            delete.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{b}"),
            None
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(
            delete.clone(),
            route,
            &format!("/datasets/{dataset}/examples/{b}"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // Versions and tags.
    let versions = r
        .ok(
            get.clone(),
            "/datasets/{dataset_id}/versions",
            &format!("/datasets/{dataset}/versions?limit=2"),
            None,
        )
        .await;
    assert_eq!(versions["items"][0]["version"], 4);
    assert_eq!(
        r.status(
            get.clone(),
            "/datasets/{dataset_id}/versions",
            &format!("/datasets/{missing}/versions"),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let route = "/datasets/{dataset_id}/tags/{tag}";
    let tagged = r
        .ok(
            put.clone(),
            route,
            &format!("/datasets/{dataset}/tags/prod"),
            Some(&json!({"version": 1})),
        )
        .await;
    assert_eq!(tagged["tags"], json!(["prod"]));
    for (tag, body, status) in [
        ("latest", json!({"version": 1}), StatusCode::BAD_REQUEST),
        ("prod", json!({"version": 99}), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            r.status(
                put.clone(),
                route,
                &format!("/datasets/{dataset}/tags/{tag}"),
                Some(&body)
            )
            .await,
            status
        );
    }
    r.ok(
        get.clone(),
        "/datasets/{dataset_id}/examples",
        &format!("/datasets/{dataset}/examples?tag=prod"),
        None,
    )
    .await;
    for status in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        assert_eq!(
            r.status(
                delete.clone(),
                route,
                &format!("/datasets/{dataset}/tags/prod"),
                None
            )
            .await,
            status
        );
    }
    for status in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        assert_eq!(
            r.status(
                delete.clone(),
                "/datasets/{dataset_id}",
                &format!("/datasets/{dataset}"),
                None
            )
            .await,
            status
        );
    }
    empty_split_lists(r).await;
}

#[test]
fn strict_schemas_refuse_undeclared_properties() {
    let contract = Contract::load();
    let workspace = json!({"$ref": "#/components/schemas/Workspace"});
    let valid = json!({
        "id": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
        "organization_id": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
        "name": "w", "created_at": "2026-10-27T17:44:24.932410Z",
    });
    assert!(contract.validate("w", &workspace, &valid).is_ok());
    let mut extra = valid.clone();
    extra["surprise"] = json!(1);
    assert!(contract.validate("w", &workspace, &extra).is_err());
    let mut bad_format = valid;
    bad_format["created_at"] = json!("yesterday");
    assert!(contract.validate("w", &workspace, &bad_format).is_err());
    // allOf composites stay strict while their members accept each other.
    let created = json!({"$ref": "#/components/schemas/ApiKeyCreated"});
    let key = json!({
        "id": "01a17e76-9c64-738e-9cc4-e33934b7a2de", "name": "k",
        "prefix": "orr_abcdefghijkl", "created_at": "2026-10-27T17:44:24.932410Z",
        "key": "orr_abcdefghijkl_secret", "role": "member",
    });
    assert!(contract.validate("k", &created, &key).is_ok());
    let mut unknown = key;
    unknown["other"] = json!(true);
    assert!(contract.validate("k", &created, &unknown).is_err());
}

#[test]
fn nested_and_composed_schemas_are_strict_too() {
    let contract = Contract::load();
    let page = json!({"$ref": "#/components/schemas/RunPage"});
    let run = json!({
        "id": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
        "trace_id": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
        "project_id": "01a17e76-9c64-738e-9cc4-e33934b7a2de",
        "is_root": true, "status": "success", "start_time": "2026-10-27T17:44:24.932410Z",
        "tags": [], "metadata": {"k": "v"}, "event_count": 2,
    });
    assert!(
        contract
            .validate("p", &page, &json!({"items": [run], "next_cursor": null}))
            .is_ok()
    );
    let mut drifted = run.clone();
    drifted["latency"] = json!(1);
    assert!(
        contract
            .validate(
                "p",
                &page,
                &json!({"items": [drifted], "next_cursor": null})
            )
            .is_err()
    );
    let mut wrong = run.clone();
    wrong["metadata"] = json!({"k": 1});
    assert!(
        contract
            .validate("p", &page, &json!({"items": [wrong], "next_cursor": null}))
            .is_err()
    );
    let detail = json!({"$ref": "#/components/schemas/RunDetail"});
    let mut full = run;
    full["inputs"] = json!({"value": {"q": 1}, "offloaded": false});
    full["links"] = json!([]);
    assert!(contract.validate("d", &detail, &full).is_ok());
    full["inputs"]["extra"] = json!(1);
    assert!(contract.validate("d", &detail, &full).is_err());
    full["inputs"] = json!({"value": {"q": 1}, "offloaded": false});
    full["unknown"] = json!(1);
    assert!(contract.validate("d", &detail, &full).is_err());
}

/// Evaluators, their revisions and dry run, and evaluator rules with
/// their backfills and statistics.
async fn evaluators(f: &Fixture, r: &Recorder, root: RunId) {
    let (get, post, put, delete) = (Method::GET, Method::POST, Method::PUT, Method::DELETE);
    let addr = support::fake_provider().await;
    let credential = r
        .ok(
            post.clone(),
            "/provider-credentials",
            "/provider-credentials",
            Some(
                &json!({"name": "judge credential", "base_url": format!("http://{addr}/v1"),
                         "api_key": "sk-judge"}),
            ),
        )
        .await;
    let credential = credential["id"].as_str().unwrap().to_owned();
    let judge = json!({
        "name": "correctness",
        "description": "grades answers",
        "kind": "llm_judge",
        "config": {
            "messages": [{"role": "user", "content": "Grade {{outputs}} for {{inputs}}"}],
            "output_schema": {"type": "object", "properties": {
                "reasoning": {"type": "string"},
                "correct": {"type": "boolean"}}},
            "comment_field": "reasoning",
            "model": "fake/model",
            "max_tokens": 64
        },
        "provider_credential_id": credential
    });
    let route = "/evaluators";
    let created = r.ok(post.clone(), route, route, Some(&judge)).await;
    assert_eq!(created["revision"], 1);
    assert_eq!(created["feedback_keys"], json!(["correct"]));
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.status(post.clone(), route, route, Some(&judge)).await,
        StatusCode::CONFLICT
    );
    let mut bad = judge.clone();
    bad["config"]["messages"][0]["content"] = json!("{{input}}");
    let refused = r.call(post.clone(), route, route, Some(&bad), None).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refused.body["error"]["details"]["field"],
        "config.messages[0].content"
    );
    let mut foreign = judge.clone();
    foreign["name"] = json!("other");
    foreign["provider_credential_id"] = json!(uuid::Uuid::now_v7());
    assert_eq!(
        r.status(post.clone(), route, route, Some(&foreign)).await,
        StatusCode::NOT_FOUND
    );
    let code = json!({"name": "length", "kind": "code", "feedback_keys": ["length"],
                      "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n",
                                 "timeout_seconds": 5}});
    let code = r.ok(post.clone(), route, route, Some(&code)).await;
    assert_eq!(code["config"]["memory_mb"], 512);
    r.ok(get.clone(), route, route, None).await;

    let item = "/evaluators/{evaluator_id}";
    let uri = format!("/evaluators/{id}");
    r.ok(get.clone(), item, &uri, None).await;
    let missing = format!("/evaluators/{}", uuid::Uuid::now_v7());
    assert_eq!(
        r.status(get.clone(), item, &missing, None).await,
        StatusCode::NOT_FOUND
    );
    let mut next = judge.clone();
    next["config"]["max_tokens"] = json!(32);
    let replaced = r.ok(put.clone(), item, &uri, Some(&next)).await;
    assert_eq!(replaced["revision"], 2);
    let mut kind = judge.clone();
    kind["kind"] = json!("code");
    kind["config"] = json!({"source": "def evaluate(run, example): pass"});
    kind["provider_credential_id"] = Value::Null;
    kind["feedback_keys"] = json!(["k"]);
    assert_eq!(
        r.status(put.clone(), item, &uri, Some(&kind)).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        r.status(put.clone(), item, &missing, Some(&next)).await,
        StatusCode::NOT_FOUND
    );
    let revision = "/evaluators/{evaluator_id}/revisions/{revision}";
    let first = r
        .ok(get.clone(), revision, &format!("{uri}/revisions/1"), None)
        .await;
    assert_eq!(first["config"]["max_tokens"], 64);
    assert_eq!(
        r.status(get.clone(), revision, &format!("{uri}/revisions/9"), None)
            .await,
        StatusCode::NOT_FOUND
    );

    // A dry run: a worker that answers with the feedback it would write.
    let token = f.pg.meta.worker_tokens().create("evaluator").await.unwrap();
    let token = token.token.expose().clone();
    let worker = {
        let router = r.router.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let lease = format!("{}/worker/jobs/lease", orrery_api::v1::PREFIX);
            let body = json!({"worker_id": "judge", "kinds": ["evaluate_run"],
                              "wait_seconds": 10});
            let answer = send(
                &router,
                request(Method::POST, &lease, Some(&token), Some(&body)),
            )
            .await;
            let job = answer.body["jobs"][0].clone();
            let key = job["job_key"].as_str().unwrap().to_owned();
            let reference = &job["payload"]["evaluator"];
            let read = format!(
                "{}/evaluators/{}/revisions/{}",
                orrery_api::v1::PREFIX,
                reference["id"].as_str().unwrap(),
                reference["revision"]
            );
            let revision = send(&router, request(Method::GET, &read, Some(&key), None)).await;
            let other = format!(
                "{}/evaluators/{}/revisions/1",
                orrery_api::v1::PREFIX,
                reference["id"].as_str().unwrap()
            );
            let forbidden = send(&router, request(Method::GET, &other, Some(&key), None)).await;
            let complete = format!(
                "{}/worker/jobs/{}/complete",
                orrery_api::v1::PREFIX,
                job["id"].as_str().unwrap()
            );
            let result = json!({"worker_id": "judge", "attempt": job["attempts"], "result": {
                "feedback_ids": [], "evaluator_run_id": job["payload"]["evaluator_run_id"],
                "feedback": [{"key": "correct", "score": true, "value": null,
                              "comment": "fine", "is_error": false}]}});
            let done = send(
                &router,
                request(Method::POST, &complete, Some(&token), Some(&result)),
            )
            .await;
            (revision, forbidden, done.status)
        })
    };
    let test = "/evaluators/test";
    let ran = r
        .ok(
            post.clone(),
            test,
            test,
            Some(&json!({"evaluator_id": id, "run_id": root, "wait_seconds": 20})),
        )
        .await;
    assert_eq!(ran["status"], "succeeded", "{ran}");
    assert_eq!(ran["result"]["feedback"][0]["key"], "correct");
    assert_eq!(ran["kind"], "evaluate_run");
    let (revision_read, forbidden, done) = worker.await.unwrap();
    assert_eq!(
        revision_read.status,
        StatusCode::OK,
        "{}",
        revision_read.body
    );
    assert_eq!(revision_read.body["revision"], 2);
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert_eq!(done, StatusCode::OK);
    // Nobody leases this one: it is still queued when the wait ends.
    let mut draft = judge.clone();
    draft["name"] = json!("draft");
    let queued = r
        .call(
            post.clone(),
            test,
            test,
            Some(&json!({"evaluator": draft, "run_id": root, "wait_seconds": 0})),
            None,
        )
        .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED, "{}", queued.body);
    assert!(queued.body["payload"]["evaluator"]["definition"]["config_json"].is_string());
    for body in [
        json!({"run_id": root}),
        json!({"evaluator_id": id, "evaluator": judge, "run_id": root}),
        json!({"evaluator_id": id, "run_id": root, "dataset_id": uuid::Uuid::now_v7()}),
        json!({"evaluator_id": id, "run_id": root, "wait_seconds": 61}),
    ] {
        assert_eq!(
            r.status(post.clone(), test, test, Some(&body)).await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    for body in [
        json!({"evaluator_id": uuid::Uuid::now_v7(), "run_id": root}),
        json!({"evaluator_id": id, "run_id": uuid::Uuid::now_v7()}),
    ] {
        assert_eq!(
            r.status(post.clone(), test, test, Some(&body)).await,
            StatusCode::NOT_FOUND,
            "{body}"
        );
    }

    // Rules.
    let run = r
        .ok(
            get.clone(),
            "/runs/{run_id}",
            &format!("/runs/{root}"),
            None,
        )
        .await;
    let project = run["project_id"].as_str().unwrap().to_owned();
    let route = "/evaluator-rules";
    let rule = json!({"name": "online", "evaluator_id": id, "target_kind": "project",
                      "project_id": project, "sampling_rate": 0.5,
                      "filter": {"op": "eq", "field": "run_type", "value": "llm"}});
    let created = r.ok(post.clone(), route, route, Some(&rule)).await;
    assert_eq!(created["grace_seconds"], 10);
    assert_eq!(created["backfill"], Value::Null);
    let rule_id = created["id"].as_str().unwrap().to_owned();
    for (field, value) in [
        ("sampling_rate", json!(0)),
        ("grace_seconds", json!(3601)),
        ("dataset_id", json!(uuid::Uuid::now_v7())),
        ("filter", json!({"op": "search", "query": "x"})),
        ("target_kind", json!("experiment")),
    ] {
        let mut bad = rule.clone();
        bad[field] = value;
        assert_eq!(
            r.status(post.clone(), route, route, Some(&bad)).await,
            StatusCode::BAD_REQUEST,
            "{field}"
        );
    }
    for (field, value) in [
        ("evaluator_id", json!(uuid::Uuid::now_v7())),
        ("project_id", json!(uuid::Uuid::now_v7())),
    ] {
        let mut bad = rule.clone();
        bad[field] = value;
        assert_eq!(
            r.status(post.clone(), route, route, Some(&bad)).await,
            StatusCode::NOT_FOUND,
            "{field}"
        );
    }
    r.ok(get.clone(), route, route, None).await;
    let listed = r
        .ok(
            get.clone(),
            route,
            &format!("{route}?project_id={project}&evaluator_id={id}"),
            None,
        )
        .await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        r.status(get.clone(), route, &format!("{route}?project_id=x"), None)
            .await,
        StatusCode::BAD_REQUEST
    );
    let item = "/evaluator-rules/{rule_id}";
    let uri = format!("/evaluator-rules/{rule_id}");
    r.ok(get.clone(), item, &uri, None).await;
    let missing = format!("/evaluator-rules/{}", uuid::Uuid::now_v7());
    assert_eq!(
        r.status(get.clone(), item, &missing, None).await,
        StatusCode::NOT_FOUND
    );
    let mut disabled = rule.clone();
    disabled["enabled"] = json!(false);
    disabled["filter"] = Value::Null;
    let replaced = r.ok(put.clone(), item, &uri, Some(&disabled)).await;
    assert_eq!(replaced["enabled"], false);
    assert_eq!(replaced["filter"], Value::Null);
    assert_eq!(
        r.status(put.clone(), item, &missing, Some(&disabled)).await,
        StatusCode::NOT_FOUND
    );
    let backfill = "/evaluator-rules/{rule_id}/backfill";
    let started = r
        .ok(
            post.clone(),
            backfill,
            &format!("{uri}/backfill"),
            Some(&json!({"start_time": "2026-10-01T00:00:00Z"})),
        )
        .await;
    assert_eq!(started["backfill"]["status"], "running");
    for body in [
        json!({"start_time": "2099-01-01T00:00:00Z"}),
        json!({"start_time": "2020-01-01T00:00:00Z"}),
        json!({"start_time": "2026-10-01T00:00:00Z", "end_time": "2099-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            r.status(
                post.clone(),
                backfill,
                &format!("{uri}/backfill"),
                Some(&body)
            )
            .await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
    assert_eq!(
        r.status(
            post.clone(),
            backfill,
            &format!("{missing}/backfill"),
            Some(&json!({"start_time": "2026-10-01T00:00:00Z"}))
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let stats = "/evaluator-rules/{rule_id}/stats";
    let read = r
        .ok(get.clone(), stats, &format!("{uri}/stats"), None)
        .await;
    assert_eq!(read["jobs"]["queued"], 0);
    assert_eq!(read["backfill"]["status"], "running");
    assert_eq!(
        r.status(get.clone(), stats, &format!("{missing}/stats"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        r.status(delete.clone(), item, &uri, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(delete.clone(), item, &uri, None).await,
        StatusCode::NOT_FOUND
    );

    // Deleting an evaluator frees its name; its revisions are gone for
    // users.
    let item = "/evaluators/{evaluator_id}";
    let uri = format!("/evaluators/{id}");
    assert_eq!(
        r.status(delete.clone(), item, &uri, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(delete.clone(), item, &uri, None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        r.status(get.clone(), revision, &format!("{uri}/revisions/1"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    r.ok(post.clone(), "/evaluators", "/evaluators", Some(&judge))
        .await;
}

/// Annotation queue settings, membership, reservation and review responses.
async fn annotations(r: &Recorder, run: RunId) {
    let queue = r
        .ok(
            Method::POST,
            "/annotation-queues",
            "/annotation-queues",
            Some(&json!({
                "name": "contract-reviews", "rubric_instructions": "Review the answer",
                "rubric_items": [{"feedback_key": "verdict", "is_required": true}],
                "reservation_seconds": 60
            })),
        )
        .await;
    let id = queue["id"].as_str().unwrap();
    let route = "/annotation-queues/{queue_id}";
    let uri = format!("/annotation-queues/{id}");
    r.ok(
        Method::GET,
        "/annotation-queues",
        "/annotation-queues?limit=1",
        None,
    )
    .await;
    r.ok(Method::GET, route, &uri, None).await;
    r.ok(Method::PUT, route, &uri, Some(&json!({"name": "contract-reviews-updated", "description": null,
        "rubric_items": [{"feedback_key": "verdict", "description": "Pass or fail", "is_required": true}]}))).await;
    assert_eq!(
        r.status(
            Method::DELETE,
            "/feedback-configs/{feedback_key}",
            "/feedback-configs/verdict",
            None
        )
        .await,
        StatusCode::CONFLICT
    );
    let member_route = "/annotation-queues/{queue_id}/items";
    let member_uri = format!("{uri}/items");
    let members = r
        .ok(
            Method::POST,
            member_route,
            &member_uri,
            Some(&json!({"run_ids": [run]})),
        )
        .await;
    let item = members["items"][0]["id"].as_str().unwrap();
    r.ok(
        Method::GET,
        member_route,
        &format!("{member_uri}?status=pending"),
        None,
    )
    .await;
    let next_route = "/annotation-queues/{queue_id}/items/next";
    let next_uri = format!("{member_uri}/next");
    let reserved = r
        .ok(
            Method::POST,
            next_route,
            &next_uri,
            Some(&json!({"reviewer": "Alice"})),
        )
        .await;
    assert_eq!(reserved["id"], item);
    assert_eq!(
        r.status(
            Method::POST,
            next_route,
            &next_uri,
            Some(&json!({"reviewer": "Bob"}))
        )
        .await,
        StatusCode::NO_CONTENT
    );
    let submit_route = "/annotation-queues/{queue_id}/items/{item_id}/submit";
    let submit_uri = format!("{member_uri}/{item}/submit");
    assert_eq!(r.status(Method::POST, submit_route, &submit_uri, Some(&json!({"status": "completed", "reviewer": "Bob", "scores": [{"key": "verdict", "score": true}]}))).await, StatusCode::CONFLICT);
    assert_eq!(
        r.status(
            Method::POST,
            submit_route,
            &submit_uri,
            Some(&json!({"status": "completed", "reviewer": "Alice"}))
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    let submitted = r.ok(Method::POST, submit_route, &submit_uri, Some(&json!({"status": "completed", "reviewer": "Alice", "scores": [{"key": "verdict", "score": true, "value": "Pass"}]}))).await;
    assert_eq!(submitted["feedback"][0]["source_type"], "app");
    assert_eq!(submitted["feedback"][0]["source_metadata"]["queue_id"], id);
    r.ok(Method::GET, route, &uri, None).await;
    assert_eq!(
        r.status(Method::POST, next_route, &next_uri, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(
            Method::DELETE,
            "/annotation-queues/{queue_id}/items/{item_id}",
            &format!("{member_uri}/{item}"),
            None
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(Method::DELETE, route, &uri, None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        r.status(Method::GET, route, &uri, None).await,
        StatusCode::NOT_FOUND
    );
}
