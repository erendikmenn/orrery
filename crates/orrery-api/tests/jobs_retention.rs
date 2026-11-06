//! Compacted job detail and retry are distinct public outcomes.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod support;
use axum::http::{Method, StatusCode};
use orrery_core::{job::JobKind, time::Timestamp};
use orrery_queue::{JobQueue, NewJob, QueueConfig};
use support::{Fixture, request, send};

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn compacted_job_lookup_is_404_and_retry_is_409_without_execution() {
    let f = Fixture::new().await;
    let router = f.router();
    let queue = JobQueue::new(f.pg.meta.pool().clone(), QueueConfig::default());
    let new = NewJob::new(JobKind::new("credential_check").unwrap(), "retained");
    let id = queue
        .enqueue(&f.scope, std::slice::from_ref(&new))
        .await
        .unwrap()[0]
        .id;
    queue.cancel(&f.scope, id).await.unwrap();
    assert_eq!(
        queue
            .compact_before(Timestamp::parse("2100-01-01T00:00:00Z").unwrap(), 500)
            .await
            .unwrap(),
        1
    );
    for (method, path, status, code) in [
        (
            Method::GET,
            format!("/api/v1/jobs/{id}"),
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            Method::POST,
            format!("/api/v1/jobs/{id}/retry"),
            StatusCode::CONFLICT,
            "conflict",
        ),
    ] {
        let answer = send(&router, request(method, &path, Some(&f.key), None)).await;
        assert_eq!(answer.status, status);
        assert_eq!(answer.body["error"]["code"], code);
    }
    let duplicate = queue.enqueue(&f.scope, &[new]).await.unwrap();
    assert_eq!(duplicate[0].id, id);
    assert!(!duplicate[0].created);
    assert!(queue.get(&f.scope, id).await.unwrap().is_none());
    f.drop().await;
}
