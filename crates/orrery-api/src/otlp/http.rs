//! OTLP/HTTP: `POST /v1/traces` and `POST /langsmith/otel/v1/traces`.
//!
//! The handler authenticates the request (`x-api-key` or Bearer), checks
//! its `Content-Type` (protobuf or JSON; 415 otherwise), hands the body to
//! ingest as a stream and answers 200 with an `ExportTraceServiceResponse`
//! in the request's encoding, carrying `partial_success` when some spans
//! were rejected. A rejection of the request as a whole is a
//! `google.rpc.Status` in the same encoding.

use axum::body::Body;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::ErrorCode;
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::otlp::response::export_response;
use orrery_ingest::{OtlpRequest, OtlpTransport, RequestInfo};

use super::{error_response, ingest_error_response, unsupported_content_type};
use crate::auth::{AuthRejection, AuthSurface, LangSmithOtlpApi, OtlpApi, Tenant};
use crate::state::AppState;

/// The OTLP export path.
pub const TRACES_PATH: &str = "/v1/traces";
/// The OTLP export path of the LangSmith SDK's OpenTelemetry mode.
pub const LANGSMITH_TRACES_PATH: &str = "/langsmith/otel/v1/traces";
/// The header naming the project of every span of a request.
pub const PROJECT_HEADER: &str = "langsmith-project";

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

async fn export<S: AuthSurface>(
    state: AppState,
    tenant: Result<Tenant<S>, AuthRejection<S>>,
    uri: &OriginalUri,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let Some(format) =
        OtlpFormat::from_content_type(header(headers, header::CONTENT_TYPE.as_str()))
    else {
        return unsupported_content_type();
    };
    let tenant = match tenant {
        Ok(tenant) => tenant,
        Err(rejection) => {
            return error_response(
                orrery_core::error::HasErrorCode::error_code(&rejection.error),
                &rejection.error.to_string(),
                format,
            );
        }
    };
    let Some(ingest) = state.ingest() else {
        return error_response(
            ErrorCode::Unavailable,
            "this orrery process does not serve OTLP ingest",
            format,
        );
    };
    let request = OtlpRequest {
        info: RequestInfo {
            scope: *tenant.scope(),
            job_trace: None,
            path: uri.path(),
            content_type: header(headers, header::CONTENT_TYPE.as_str()),
            content_encoding: header(headers, header::CONTENT_ENCODING.as_str()),
            content_length: header(headers, header::CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
        },
        transport: OtlpTransport::Http(format),
        project: headers.get(PROJECT_HEADER).map(HeaderValue::as_bytes),
    };
    match ingest.otlp(request, body.into_data_stream()).await {
        Ok(outcome) => (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static(format.content_type()),
            )],
            export_response(&outcome, format),
        )
            .into_response(),
        Err(err) => ingest_error_response(&err, format),
    }
}

/// `POST /v1/traces`.
pub async fn traces(
    State(state): State<AppState>,
    tenant: Result<Tenant<OtlpApi>, AuthRejection<OtlpApi>>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    export(state, tenant, &uri, &headers, body).await
}

/// `POST /langsmith/otel/v1/traces`.
pub async fn langsmith_traces(
    State(state): State<AppState>,
    tenant: Result<Tenant<LangSmithOtlpApi>, AuthRejection<LangSmithOtlpApi>>,
    uri: OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    export(state, tenant, &uri, &headers, body).await
}
