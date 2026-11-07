//! Exact numeric payload bytes across ingest, storage and HTTP reads.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]
mod support;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use orrery_core::ids::RunId;
use orrery_ingest::testing::Multipart;
use orrery_storage::Storage as _;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn numeric_tokens_survive_each_run_transport_preview_and_offload_boundary() {
    let f = Fixture::new().await;
    let router = f.router();
    let mut expected = Vec::new();
    for (transport, size) in [65535, 65536, 65537].into_iter().enumerate() {
        let run = RunId::new_v7();
        let base = r#"{"big":18446744073709551617,"e":1E+003,"huge":1e400,"n":-0,"pad":""}"#;
        let payload = base.replace(
            r#""pad":"""#,
            &format!(r#""pad":"{}""#, "x".repeat(size - base.len())),
        );
        assert_eq!(payload.len(), size);
        let mut event = root_run(run, ago(10), "numbers", "number", "chain");
        event["inputs"] = orrery_core::json::parse(&payload).unwrap();
        let answer = match transport {
            0 => {
                send(
                    &router,
                    request(Method::POST, "/langsmith/runs", Some(&f.key), Some(&event)),
                )
                .await
            }
            1 => {
                send(
                    &router,
                    request(
                        Method::POST,
                        "/langsmith/runs/batch",
                        Some(&f.key),
                        Some(&serde_json::Value::Object(serde_json::Map::from_iter([(
                            "post".into(),
                            serde_json::Value::Array(vec![event]),
                        )]))),
                    ),
                )
                .await
            }
            _ => {
                let body = Multipart::new().json(&format!("post.{run}"), &event).part(
                    &format!("post.{run}.outputs"),
                    "application/json",
                    b"{\"result\":1E003}",
                );
                let req = Request::post("/langsmith/runs/multipart")
                    .header("x-api-key", &f.key)
                    .header("content-type", body.content_type())
                    .body(Body::from(body.finish()))
                    .unwrap();
                send(&router, req).await
            }
        };
        assert!(answer.status.is_success(), "{}", answer.body);
        let stored =
            f.ch.storage
                .get_run(&f.scope, run, None)
                .await
                .unwrap()
                .unwrap();
        let input = stored.inputs.unwrap();
        assert_eq!(input.pointer.is_some(), size > 65536);
        assert!(
            input.text.starts_with(
                r#"{"big":18446744073709551617,"e":1E+003,"huge":1e400,"n":-0,"pad":""#
            )
        );
        let full = send(
            &router,
            request(
                Method::GET,
                &format!("/api/v1/runs/{run}/payloads/inputs"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(full.status, StatusCode::OK);
        assert_eq!(std::str::from_utf8(&full.bytes).unwrap(), payload);
        let sdk = send(
            &router,
            request(
                Method::GET,
                &format!("/langsmith/runs/{run}"),
                Some(&f.key),
                None,
            ),
        )
        .await;
        assert_eq!(sdk.status, StatusCode::OK);
        assert!(
            std::str::from_utf8(&sdk.bytes)
                .unwrap()
                .contains(&format!("\"inputs\":{payload}"))
        );
        if size <= 65536 {
            let native = send(
                &router,
                request(
                    Method::GET,
                    &format!("/api/v1/runs/{run}"),
                    Some(&f.key),
                    None,
                ),
            )
            .await;
            assert_eq!(native.status, StatusCode::OK);
            assert!(
                std::str::from_utf8(&native.bytes)
                    .unwrap()
                    .contains(&format!("\"value\":{payload}"))
            );
            let selected = send(
                &router,
                request(
                    Method::POST,
                    "/langsmith/runs/query",
                    Some(&f.key),
                    Some(&json!({"id":[run],"select":["inputs"]})),
                ),
            )
            .await;
            assert_eq!(selected.status, StatusCode::OK);
            assert!(
                std::str::from_utf8(&selected.bytes)
                    .unwrap()
                    .contains(&format!("\"inputs\":{payload}"))
            );
        }
        expected.push((run, payload));
    }
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "numbers")
            .await
            .unwrap()
            .unwrap();
    let query = json!({"project_ids":[project.id],"time_range":{"from":ago(100),"to":ago(-10)}});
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
    assert_eq!(answer.status, StatusCode::OK);
    for (id, payload) in expected {
        let row = answer.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id.to_string())
            .unwrap();
        assert_eq!(
            row["inputs_preview"],
            payload.chars().take(2048).collect::<String>()
        );
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn native_example_create_and_patch_preserve_numeric_lexemes_and_customer_keys() {
    let f = Fixture::new().await;
    let router = f.router();
    let answer = send(
        &router,
        request(
            Method::POST,
            "/api/v1/datasets",
            Some(&f.key),
            Some(&json!({"name":"numbers"})),
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED);
    let dataset = answer.body["id"].as_str().unwrap();
    let lexical = r#"{"$serde_json::private::Number":"customer data","big":18446744073709551617,"huge":1e400,"n":-0,"z":1E003}"#;
    let body = orrery_core::json::parse(&format!(
        "{{\"examples\":[{{\"inputs\":{lexical},\"outputs\":{lexical}}}]}}"
    ))
    .unwrap();
    let written = send(
        &router,
        request(
            Method::POST,
            &format!("/api/v1/datasets/{dataset}/examples"),
            Some(&f.key),
            Some(&body),
        ),
    )
    .await;
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
    let example = written.body["example_ids"][0].as_str().unwrap();
    let path = format!("/api/v1/datasets/{dataset}/examples/{example}");
    let read = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
    assert_eq!(read.status, StatusCode::OK);
    assert!(
        std::str::from_utf8(&read.bytes)
            .unwrap()
            .contains(&format!("\"inputs\":{lexical}"))
    );
    let listed = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/datasets/{dataset}/examples"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert!(
        std::str::from_utf8(&listed.bytes)
            .unwrap()
            .contains(&format!("\"inputs\":{lexical}"))
    );
    let update =
        orrery_core::json::parse(r#"{"inputs":{"e":1e-9999},"outputs":{"n":-0,"z":2.00}}"#)
            .unwrap();
    let answer = send(
        &router,
        request(Method::PATCH, &path, Some(&f.key), Some(&update)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let read = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
    let raw = std::str::from_utf8(&read.bytes).unwrap();
    assert!(raw.contains(r#""inputs":{"e":1e-9999}"#));
    assert!(raw.contains(r#""outputs":{"n":-0,"z":2.00}"#));
    f.drop().await;
}

/// One metadata-bearing write per route that stores into a `jsonb` column.
fn metadata_writes(number: &str, n: usize) -> Vec<(Method, String, serde_json::Value)> {
    let object = orrery_core::json::parse(&format!(r#"{{"x":{number}}}"#)).unwrap();
    let name = format!("numbers-{n}-{}", RunId::new_v7());
    vec![
        (
            Method::POST,
            "/api/v1/datasets".to_owned(),
            json!({"name": format!("{name}-a"), "metadata": object}),
        ),
        (
            Method::POST,
            "/api/v1/projects".to_owned(),
            json!({"name": format!("{name}-b"), "metadata": object}),
        ),
        (
            Method::POST,
            "/langsmith/datasets".to_owned(),
            json!({"name": format!("{name}-c"), "extra": {"metadata": object}}),
        ),
        (
            Method::POST,
            "/langsmith/datasets".to_owned(),
            json!({"name": format!("{name}-d"), "inputs_schema_definition": object}),
        ),
        (
            Method::POST,
            "/langsmith/sessions".to_owned(),
            json!({"name": format!("{name}-e"), "extra": object}),
        ),
    ]
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn numbers_outside_binary64_stay_out_of_jsonb_on_every_route() {
    let f = Fixture::new().await;
    let router = f.router();
    let dataset = send(
        &router,
        request(
            Method::POST,
            "/langsmith/datasets",
            Some(&f.key),
            Some(&json!({"name": "numbers-examples"})),
        ),
    )
    .await;
    assert_eq!(dataset.status, StatusCode::OK, "{}", dataset.body);
    let dataset_id = dataset.body["id"].as_str().unwrap().to_owned();
    for (n, number) in [
        "1e400",
        "1e200000",
        "1e999999",
        "1e131073",
        "-1e200000",
        "1E+400",
    ]
    .into_iter()
    .enumerate()
    {
        let mut writes = metadata_writes(number, n);
        writes.push((
            Method::POST,
            "/langsmith/examples".to_owned(),
            json!({
                "dataset_id": dataset_id,
                "inputs": {"q": 1},
                "metadata": orrery_core::json::parse(&format!(r#"{{"x":{number}}}"#)).unwrap(),
            }),
        ));
        for (method, path, body) in writes {
            let answer = send(&router, request(method, &path, Some(&f.key), Some(&body))).await;
            assert!(
                matches!(
                    answer.status,
                    StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
                ),
                "{path} {number}: {} {}",
                answer.status,
                answer.body
            );
            let text = answer.body.to_string();
            assert!(
                ["metadata", "extra", "inputs_schema"]
                    .iter()
                    .any(|field| text.contains(field)),
                "{path} {number}: {text}"
            );
        }
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stored_metadata_stays_bounded_by_what_was_sent() {
    let f = Fixture::new().await;
    let router = f.router();
    // Finite in binary64, so stored; a token that Postgres numeric would
    // expand by a factor of a thousand reads back as the number it is.
    for (n, number) in ["1e-200000", "1e-999999", "1e308", "0.1e-16000"]
        .into_iter()
        .enumerate()
    {
        for (method, path, body) in metadata_writes(number, n) {
            let sent = body.to_string().len();
            let answer = send(&router, request(method, &path, Some(&f.key), Some(&body))).await;
            assert!(
                answer.status.is_success(),
                "{path} {number}: {}",
                answer.body
            );
            assert!(
                answer.bytes.len() < sent + 2_048,
                "{path} {number}: {sent} bytes became {}",
                answer.bytes.len()
            );
        }
    }
    // A list reads them back small as well.
    let listed = send(
        &router,
        request(
            Method::GET,
            "/api/v1/datasets?limit=100",
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(listed.status, StatusCode::OK);
    assert!(listed.bytes.len() < 64 * 1024, "{}", listed.bytes.len());

    // Integers past UInt64 are not exact here: metadata is structural JSON.
    let metadata = orrery_core::json::parse(r#"{"big":18446744073709551617,"n":12}"#).unwrap();
    let created = send(
        &router,
        request(
            Method::POST,
            "/api/v1/datasets",
            Some(&f.key),
            Some(&json!({"name": "numbers-structural", "metadata": metadata})),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["metadata"]["n"], json!(12));
    assert_eq!(
        created.body["metadata"]["big"].as_f64(),
        Some(18_446_744_073_709_551_616.0)
    );

    // A filter with such a number is refused, not a 500.
    let refused = send(
        &router,
        request(
            Method::GET,
            "/langsmith/sessions?metadata=%7B%22x%22%3A1e999999%7D",
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert!(refused.status.is_client_error(), "{}", refused.status);
    f.drop().await;
}

/// The URL-encoded metadata filter `{"x":<number>}`.
fn metadata_query(number: &str) -> String {
    format!("metadata=%7B%22x%22%3A{number}%7D")
}

/// This pins the routes and real `@>` semantics. Any orrery-api test build has
/// `float_roundtrip`, so the conversion itself is pinned in orrery-core, by
/// `binary64_numbers_are_the_nearest_value_of_the_token` run alone.
#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn jsonb_holds_the_nearest_value_and_a_filter_can_miss_an_older_row() {
    let f = Fixture::new().await;
    let router = f.router();
    let dataset = send(
        &router,
        request(
            Method::POST,
            "/langsmith/datasets",
            Some(&f.key),
            Some(&json!({"name": "numbers-nearest"})),
        ),
    )
    .await;
    assert_eq!(dataset.status, StatusCode::OK, "{}", dataset.body);
    let dataset_id = dataset.body["id"].as_str().unwrap().to_owned();
    let example = |number: &str| {
        let metadata = orrery_core::json::parse(&format!(r#"{{"x":{number}}}"#)).unwrap();
        json!({"dataset_id": dataset_id, "inputs": {"q": 1}, "metadata": metadata})
    };
    // Every written row takes the nearest value, on the example route too.
    // jsonb spells it as numeric does, so the value is what reads back.
    let mut ids = Vec::new();
    for (number, stored) in [
        ("0.018424799999999998", 0.018_424_799_999_999_998),
        ("9007199254740993.0", 9_007_199_254_740_992.0),
        ("1.7976931348623158e308", f64::MAX),
    ] {
        let body = example(number);
        let created = send(
            &router,
            request(
                Method::POST,
                "/langsmith/examples",
                Some(&f.key),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(created.status, StatusCode::OK, "{number}: {}", created.body);
        assert_eq!(
            created.body["metadata"]["x"].as_f64(),
            Some(stored),
            "{number}"
        );
        ids.push(created.body["id"].as_str().unwrap().to_owned());
    }

    // A row the earlier conversion wrote, holding the neighbouring value:
    // nothing migrates it.
    let old = send(
        &router,
        request(
            Method::POST,
            "/langsmith/examples",
            Some(&f.key),
            Some(&example("0.018424799999999998")),
        ),
    )
    .await;
    assert_eq!(old.status, StatusCode::OK, "{}", old.body);
    let old_id = old.body["id"].as_str().unwrap().to_owned();
    let updated = sqlx::query(
        "UPDATE example_revisions SET metadata = '{\"x\":0.0184248}'::jsonb WHERE example_id = $1",
    )
    .bind(old_id.parse::<uuid::Uuid>().unwrap())
    .execute(f.pg.meta.pool())
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1);

    let listed = |number: &str| {
        request(
            Method::GET,
            &format!(
                "/langsmith/examples?dataset={dataset_id}&{}",
                metadata_query(number)
            ),
            Some(&f.key),
            None,
        )
    };
    let matched = |answer: &support::Answer| -> Vec<String> {
        let rows = answer.body.as_array().unwrap();
        rows.iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };
    // Both spellings of one value find the row of that value, not the old row.
    for number in ["0.018424799999999998", "1.8424799999999998e-2"] {
        let found = send(&router, listed(number)).await;
        assert_eq!(found.status, StatusCode::OK, "{}", found.body);
        assert_eq!(matched(&found), vec![ids[0].clone()], "{number}");
    }
    let found = send(&router, listed("0.0184248")).await;
    assert_eq!(matched(&found), vec![old_id], "the older row's own value");
    let found = send(&router, listed("9007199254740993.0")).await;
    assert_eq!(matched(&found), vec![ids[1].clone()]);
    f.drop().await;
}

/// `depth` objects around `leaf`, as stored text.
fn nested_object(depth: usize, leaf: &str) -> String {
    format!("{}{leaf}{}", r#"{"d":"#.repeat(depth), "}".repeat(depth))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stored_usage_keeps_its_tokens_on_both_read_surfaces() {
    let f = Fixture::new().await;
    let router = f.router();
    let text = |answer: &support::Answer| String::from_utf8_lossy(&answer.bytes).into_owned();
    let details = r#""input_cost_details":{"cache":1E-07},"input_token_details":{"audio":1E+001,"cache_read":3.0,"negative":-1,"note":"x","part":1.5},"input_tokens":3.0"#;
    let plain = format!(r#"{{"big":1e22,"cost":1E-06,{details}}}"#);
    // serde_json refuses both: its nesting limit, its private number key.
    let deep = format!(r#"{{"deep":{},{details}}}"#, nested_object(200, "1E-06"));
    let private = format!(r#"{{"$serde_json::private::Number":"1",{details}}}"#);
    for usage in [plain, deep, private] {
        let run = RunId::new_v7();
        let mut event = root_run(run, ago(10), "numbers", "usage", "llm");
        event["outputs"] =
            orrery_core::json::parse(&format!(r#"{{"usage_metadata":{usage}}}"#)).unwrap();
        // `json!` would read the numbers again and respell them.
        let batch = serde_json::Map::from_iter([(
            "post".to_owned(),
            serde_json::Value::Array(vec![event]),
        )]);
        f.ingest_batch(&router, &serde_json::Value::Object(batch))
            .await;

        let read = |path: String| request(Method::GET, &path, Some(&f.key), None);
        let native = send(&router, read(format!("/api/v1/runs/{run}"))).await;
        assert_eq!(native.status, StatusCode::OK, "{}", native.body);
        assert!(
            text(&native).contains(&format!(r#""usage_details":{usage}"#)),
            "{usage}: {}",
            text(&native)
        );
        let sdk = send(&router, read(format!("/langsmith/runs/{run}"))).await;
        assert_eq!(sdk.status, StatusCode::OK, "{}", sdk.body);
        // `Answer::body` comes from `serde_json`, which refuses these outputs.
        let body = orrery_core::json::parse(&text(&sdk)).unwrap();
        assert_eq!(
            body["prompt_token_details"].to_string(),
            r#"{"audio":10,"cache_read":3,"negative":-1}"#,
            "{usage}"
        );
        assert!(
            text(&sdk).contains(r#""prompt_cost_details":{"cache":1E-07}"#),
            "{usage}: {}",
            text(&sdk)
        );
    }
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn stored_attributes_and_links_keep_their_tokens_on_read() {
    use orrery_ingest::testing::otlp;
    let f = Fixture::new().await;
    let router = f.router();
    let text = |answer: &support::Answer| String::from_utf8_lossy(&answer.bytes).into_owned();
    let (trace, span_id) = (otlp::trace_id(), otlp::span_id());
    let pairs = [("x", json!(1e22)), ("y", json!(1e-6))];
    let private = "$serde_json::private::Number";
    let mut attributes = otlp::attributes(&pairs);
    attributes.push(otlp::attribute(private, &json!("1")));
    let mut span = otlp::span(
        trace,
        span_id,
        None,
        "numbers",
        ago(10),
        Some(ago(9)),
        attributes.clone(),
    );
    span.links.push(otlp::Link {
        trace_id: bytes::Bytes::copy_from_slice(&otlp::trace_id()),
        span_id: bytes::Bytes::copy_from_slice(&otlp::span_id()),
        attributes,
        ..otlp::Link::default()
    });
    support::export_otlp(
        &router,
        &f.key,
        "numbers",
        &otlp::request(vec![], vec![span]),
    )
    .await;

    let run = otlp::run_id(trace, span_id);
    let read = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/runs/{run}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let stored = format!(r#"{{"{private}":"1","x":1e+22,"y":1e-6}}"#);
    assert!(
        text(&read).contains(&format!(r#""span":{stored}"#)),
        "{}",
        text(&read)
    );
    assert!(
        text(&read).contains(&format!(r#""attributes":{stored}"#)),
        "{}",
        text(&read)
    );
    // `Answer::body` comes from `serde_json`, which refuses the key.
    let body = orrery_core::json::parse(&text(&read)).unwrap();
    assert_eq!(body["links"].as_array().map(Vec::len), Some(1));
    f.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_extra_and_source_metadata_keep_their_tokens() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [root_run(run, ago(10), "numbers", "root", "chain")]}),
    )
    .await;
    let text = |answer: &support::Answer| String::from_utf8_lossy(&answer.bytes).into_owned();
    let created = send(
        &router,
        raw(
            Method::POST,
            "/langsmith/feedback",
            &f.key,
            format!(
                r#"{{"run_id":"{run}","key":"k","extra":{{"e":2.50E-1}},"feedback_source":{{"type":"api","metadata":{{"m":1E+003}}}}}}"#
            ),
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    let id = created.body["id"].as_str().unwrap();
    let read = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/feedback/{id}"),
            Some(&f.key),
            None,
        ),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert!(text(&read).contains(r#""m":1E+003"#), "{}", text(&read));
    assert!(text(&read).contains(r#""e":2.50E-1"#), "{}", text(&read));
    f.drop().await;
}

/// A JSON request with `body` as its exact bytes.
fn raw(method: Method, path: &str, key: &str, body: String) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("x-api-key", key)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn feedback_number_tokens_survive_writes_and_reads_on_both_surfaces() {
    let f = Fixture::new().await;
    let router = f.router();
    let run = RunId::new_v7();
    f.ingest_batch(
        &router,
        &json!({"post": [root_run(run, ago(10), "numbers", "root", "chain")]}),
    )
    .await;
    let text = |answer: &support::Answer| String::from_utf8_lossy(&answer.bytes).into_owned();
    let tokens = [r#"{"x":1E+003}"#, r#"{"x":1e999999}"#];

    let created = send(
        &router,
        raw(
            Method::POST,
            "/langsmith/feedback",
            &f.key,
            format!(
                r#"{{"run_id":"{run}","key":"k","correction":{},"value":{}}}"#,
                tokens[0], tokens[1]
            ),
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    let id = created.body["id"].as_str().unwrap().to_owned();
    let native = send(
        &router,
        raw(
            Method::POST,
            "/api/v1/feedback",
            &f.key,
            format!(
                r#"{{"run_id":"{run}","key":"n","correction":{},"value":{}}}"#,
                tokens[0], tokens[1]
            ),
        ),
    )
    .await;
    assert!(native.status.is_success(), "{}", native.body);
    let native_id = native.body["id"].as_str().unwrap().to_owned();
    for answer in [&created, &native] {
        assert!(text(answer).contains(tokens[0]), "{}", text(answer));
        assert!(text(answer).contains(tokens[1]), "{}", text(answer));
    }
    for path in [
        format!("/langsmith/feedback/{id}"),
        format!("/api/v1/feedback/{id}"),
        format!("/api/v1/feedback/{native_id}"),
        format!("/langsmith/feedback?run={run}"),
        format!("/api/v1/feedback?run_id={run}"),
    ] {
        let read = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
        assert_eq!(read.status, StatusCode::OK, "{path}: {}", read.body);
        assert!(text(&read).contains(tokens[0]), "{path}: {}", text(&read));
        assert!(text(&read).contains(tokens[1]), "{path}: {}", text(&read));
    }

    // A merge patch keeps the tokens it sets, on either surface.
    for path in [
        format!("/langsmith/feedback/{id}"),
        format!("/api/v1/feedback/{native_id}"),
    ] {
        let patched = send(
            &router,
            raw(
                Method::PATCH,
                &path,
                &f.key,
                r#"{"correction":{"y":2.50E-1}}"#.to_owned(),
            ),
        )
        .await;
        assert!(patched.status.is_success(), "{path}: {}", patched.body);
        assert!(
            text(&patched).contains(r#"{"y":2.50E-1}"#),
            "{}",
            text(&patched)
        );
        let read = send(&router, request(Method::GET, &path, Some(&f.key), None)).await;
        assert!(text(&read).contains(r#"{"y":2.50E-1}"#), "{}", text(&read));
    }
    f.drop().await;
}
