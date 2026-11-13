//! A page cursor of a newer version than this server reads answers 400
//! `cursor_version_unsupported`, so a client restarts from the first page
//! (decision K5, ADR 0038; compat U-05).
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_core::ids::RunId;
use serde_json::json;
use support::{Fixture, ago, request, root_run, send};

/// Base64url without padding, as metadata cursors are written.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_cursor_of_a_newer_version_answers_cursor_version_unsupported() {
    let f = Fixture::new().await;
    let router = f.router();
    let key = Some(f.key.as_str());
    for _ in 0..3 {
        let run = root_run(RunId::new_v7(), ago(30), "cursors", "run", "chain");
        f.ingest_batch(&router, &json!({"post": [run]})).await;
    }
    let project =
        f.pg.meta
            .projects()
            .get_by_name(&f.scope, "cursors")
            .await
            .unwrap()
            .unwrap();
    let query = |cursor: Option<&str>| {
        json!({
            "project_ids": [project.id.to_string()],
            "time_range": {"from": ago(3_600).to_rfc3339(), "to": ago(-60).to_rfc3339()},
            "limit": 1,
            "cursor": cursor,
        })
    };
    let post = |body: serde_json::Value| {
        let router = router.clone();
        async move {
            send(
                &router,
                request(Method::POST, "/api/v1/runs/query", key, Some(&body)),
            )
            .await
        }
    };
    // This server's cursor walks on.
    let first = post(query(None)).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_owned();
    assert!(cursor.starts_with("runs2."), "{cursor}");
    assert_eq!(post(query(Some(&cursor))).await.status, StatusCode::OK);

    // The same position as a later version would write it.
    let newer = cursor.replacen("runs2.", "runs3.", 1);
    let answer = post(query(Some(&newer))).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], "cursor_version_unsupported");
    assert_eq!(answer.body["error"]["details"]["field"], "cursor");
    // A cursor that is no cursor stays an invalid request.
    let answer = post(query(Some("runs2.!!!"))).await;
    assert_eq!(answer.body["error"]["code"], "invalid_request");

    // Metadata lists: a later version of their cursor.
    let id = uuid::Uuid::now_v7().simple().to_string();
    let newer = base64url(format!("m2:1:{id}").as_bytes());
    let answer = send(
        &router,
        request(
            Method::GET,
            &format!("/api/v1/projects?cursor={newer}"),
            key,
            None,
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert_eq!(answer.body["error"]["code"], "cursor_version_unsupported");
    f.drop().await;
}
