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
