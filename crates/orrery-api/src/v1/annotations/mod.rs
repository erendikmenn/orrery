//! Annotation queues and serialized human reviews (ADR 0018).

pub(crate) mod items;
pub(crate) mod reviews;
pub(crate) mod settings;

use crate::{auth::Principal, error::ApiError, langsmith::request::QueryParams, state::AppState};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_ingest::budget::Reservation;

pub(crate) fn number(params: &QueryParams, key: &str, default: u32) -> Result<u32, ApiError> {
    params
        .get(key)
        .map(|value| {
            value.parse().map_err(|_| {
                ApiError::invalid(&ValidationError::new(key, "must be an unsigned integer"))
            })
        })
        .transpose()
        .map(|n| n.unwrap_or(default))
}

pub(crate) fn caller(principal: Principal) -> String {
    match principal {
        Principal::ApiKey { key_id, .. } => format!("api-key:{key_id}"),
        Principal::Local { .. } => "local".to_owned(),
        Principal::Job { job_id } => format!("job:{job_id}"),
    }
}

pub(crate) async fn reserve(
    state: &AppState,
    reservation: &mut Reservation,
    bytes: u64,
) -> Result<(), ApiError> {
    state.reserve_read(reservation, bytes).await.ok_or_else(|| {
        ApiError::new(
            ErrorCode::Unavailable,
            "the read budget is busy; retry later",
        )
    })
}
