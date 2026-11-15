//! OTLP trace ingest (`docs/architecture.md` sections 5.2 and 11.3): thin
//! adapters onto [`orrery_ingest::Ingest::otlp`].
//!
//! - [`http`]: OTLP/HTTP at `POST /v1/traces` (the standard path, so
//!   `OTEL_EXPORTER_OTLP_ENDPOINT=http://<orrery>` works) and
//!   `POST /langsmith/otel/v1/traces` (where the LangSmith SDK's OpenTelemetry mode
//!   sends), in the processes that run ingest.
//! - [`grpc`]: OTLP/gRPC `TraceService/Export` on its own listener.
//!
//! Errors follow the OTLP specification: a `google.rpc.Status` body in the
//! request's encoding, 400 for what must not be retried, 429 and 503 with
//! `Retry-After` for what should be. Store failures are answered 503, not
//! 500, because OTLP clients do not retry a 500 and a retried export
//! merges idempotently.

pub mod grpc;
pub mod http;

use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{any, post};
use orrery_core::error::ErrorCode;
use orrery_ingest::IngestError;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::otlp::response::{GrpcCode, status_body};

use crate::error::RETRY_AFTER_SECONDS;
use crate::state::AppState;

/// The OTLP/HTTP routes outside `/langsmith` of a process with `state`
/// (`/langsmith/otel/v1/traces` is a LangSmith route,
/// [`crate::langsmith::routes`]).
pub fn routes(state: &AppState) -> Router<AppState> {
    let router = Router::new();
    if state.ingest().is_some() {
        router.route(http::TRACES_PATH, post(http::traces))
    } else {
        // Off-role, as `/langsmith/otel/v1/traces` and `/api/v1` are.
        router.route(http::TRACES_PATH, any(not_served))
    }
}

/// How long a client is asked to wait before it retries.
pub const RETRY_AFTER: Duration = Duration::from_secs(RETRY_AFTER_SECONDS as u64);

/// The HTTP status and gRPC code of an error category on the OTLP
/// surfaces, and whether the client should retry.
pub const fn otlp_status(code: ErrorCode) -> (StatusCode, GrpcCode, bool) {
    match code {
        ErrorCode::Unauthorized => (StatusCode::UNAUTHORIZED, GrpcCode::Unauthenticated, false),
        ErrorCode::Forbidden => (StatusCode::FORBIDDEN, GrpcCode::PermissionDenied, false),
        ErrorCode::PayloadTooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            GrpcCode::ResourceExhausted,
            false,
        ),
        ErrorCode::Overloaded => (StatusCode::TOO_MANY_REQUESTS, GrpcCode::Unavailable, true),
        ErrorCode::Unavailable
        | ErrorCode::Internal
        | ErrorCode::BadGateway
        | ErrorCode::GatewayTimeout => {
            (StatusCode::SERVICE_UNAVAILABLE, GrpcCode::Unavailable, true)
        }
        // K1: a blob that fails its integrity check reads the same on a retry.
        ErrorCode::BlobCorrupt => (StatusCode::BAD_GATEWAY, GrpcCode::DataLoss, false),
        ErrorCode::NotImplemented => (StatusCode::NOT_IMPLEMENTED, GrpcCode::Unimplemented, false),
        ErrorCode::MethodNotAllowed => (
            StatusCode::METHOD_NOT_ALLOWED,
            GrpcCode::Unimplemented,
            false,
        ),
        ErrorCode::UnsupportedMediaType => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            GrpcCode::InvalidArgument,
            false,
        ),
        ErrorCode::InvalidRequest
        | ErrorCode::CursorVersionUnsupported
        | ErrorCode::NotFound
        | ErrorCode::Conflict
        | ErrorCode::Unprocessable => (StatusCode::BAD_REQUEST, GrpcCode::InvalidArgument, false),
    }
}

/// `POST /v1/traces` in a process that does not run ingest: 501
/// (`UNIMPLEMENTED`) as a `google.rpc.Status` in the request's format
/// (protobuf unless it was JSON).
async fn not_served(headers: axum::http::HeaderMap) -> Response {
    let format = OtlpFormat::from_content_type(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
    )
    .unwrap_or(OtlpFormat::Protobuf);
    error_response(
        ErrorCode::NotImplemented,
        "this orrery process does not run ingest (its role is api or worker)",
        format,
    )
}

/// An OTLP/HTTP error response for an error category.
pub fn error_response(code: ErrorCode, message: &str, format: OtlpFormat) -> Response {
    let (status, grpc, retry) = otlp_status(code);
    respond(status, grpc, retry, message, format)
}

fn respond(
    status: StatusCode,
    grpc: GrpcCode,
    retry: bool,
    message: &str,
    format: OtlpFormat,
) -> Response {
    let body = status_body(grpc, message, retry.then_some(RETRY_AFTER), format);
    let mut response = (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(format.content_type()),
        )],
        body,
    )
        .into_response();
    if retry {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECONDS));
    }
    response
}

/// The OTLP/HTTP response to a failed export.
pub fn ingest_error_response(err: &IngestError, format: OtlpFormat) -> Response {
    if matches!(err, IngestError::UnsupportedEncoding) {
        return respond(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            GrpcCode::Unimplemented,
            false,
            &err.to_string(),
            format,
        );
    }
    let code = orrery_core::error::HasErrorCode::error_code(err);
    if matches!(code, ErrorCode::Internal | ErrorCode::Unavailable) {
        tracing::warn!(error = %err, "an OTLP export failed");
    } else {
        tracing::debug!(error = %err, "an OTLP export was refused");
    }
    error_response(code, &err.to_string(), format)
}

/// The response to a body in an encoding OTLP/HTTP does not define.
pub fn unsupported_content_type() -> Response {
    respond(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        GrpcCode::InvalidArgument,
        false,
        "the body must be application/x-protobuf or application/json",
        OtlpFormat::Protobuf,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_otlp_statuses() {
        for (code, status, grpc, retry) in [
            (
                ErrorCode::InvalidRequest,
                400,
                GrpcCode::InvalidArgument,
                false,
            ),
            (
                ErrorCode::Unprocessable,
                400,
                GrpcCode::InvalidArgument,
                false,
            ),
            (
                ErrorCode::Unauthorized,
                401,
                GrpcCode::Unauthenticated,
                false,
            ),
            (ErrorCode::Forbidden, 403, GrpcCode::PermissionDenied, false),
            (
                ErrorCode::PayloadTooLarge,
                413,
                GrpcCode::ResourceExhausted,
                false,
            ),
            (ErrorCode::Overloaded, 429, GrpcCode::Unavailable, true),
            (ErrorCode::Unavailable, 503, GrpcCode::Unavailable, true),
            (ErrorCode::Internal, 503, GrpcCode::Unavailable, true),
        ] {
            assert_eq!(
                otlp_status(code),
                (StatusCode::from_u16(status).unwrap(), grpc, retry)
            );
        }
        let response = error_response(ErrorCode::Overloaded, "busy", OtlpFormat::Json);
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let response =
            ingest_error_response(&IngestError::UnsupportedEncoding, OtlpFormat::Protobuf);
        assert_eq!(response.status(), 415);
        assert!(response.headers().get(header::RETRY_AFTER).is_none());
    }
}
