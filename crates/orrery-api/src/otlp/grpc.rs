//! OTLP/gRPC: `opentelemetry.proto.collector.trace.v1.TraceService/Export`
//! on its own listener (`ORRERY_OTLP_GRPC_LISTEN`).
//!
//! tonic serves HTTP/2 and turns statuses into gRPC trailers; the unary
//! call is handled here instead of through a generated server and its
//! prost codec, because ingest needs the request message as received:
//! the archive stores it unchanged, the body is read within ingest's
//! size limits and memory budget like every other request, and it is
//! decoded with ingest's lenient OTLP types. A compressed message
//! (`grpc-encoding` gzip or zstd) is decompressed by ingest within its
//! decoded-size limit.
//!
//! Credentials are `x-api-key` or `authorization: Bearer` metadata, the
//! workspace `x-workspace-id`, the project `langsmith-project`. Errors are
//! gRPC statuses with OTLP's retry semantics: `UNAVAILABLE` with a
//! `RetryInfo` detail when the client should retry (overload, a store
//! failure), `INVALID_ARGUMENT`, `UNAUTHENTICATED`, `PERMISSION_DENIED`,
//! `RESOURCE_EXHAUSTED` (too large, without `RetryInfo`) or
//! `UNIMPLEMENTED` (an unknown method or encoding) when it should not.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::http::{self, HeaderMap, HeaderValue};
use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyDataStream, StreamBody};
use hyper::body::Frame;
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_ingest::otlp::OtlpFormat;
use orrery_ingest::otlp::response::{GrpcCode, export_response, grpc_status_details};
use orrery_ingest::{IngestError, OtlpRequest, OtlpTransport, RequestInfo};
use tokio::net::TcpListener;
use tonic::body::Body;
use tonic::server::NamedService;
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Status};
use tracing::Instrument as _;

use super::{RETRY_AFTER, otlp_status};
use crate::auth::{AuthError, AuthSurface as _, OtlpApi};
use crate::state::AppState;

/// The gRPC service name.
pub const SERVICE: &str = "opentelemetry.proto.collector.trace.v1.TraceService";
/// The path of the `Export` method.
pub const EXPORT_PATH: &str = "/opentelemetry.proto.collector.trace.v1.TraceService/Export";

/// The OTLP trace service.
#[derive(Clone, Debug)]
pub struct TraceService {
    state: AppState,
}

impl TraceService {
    /// The service over `state`, which must run ingest.
    pub const fn new(state: AppState) -> Self {
        Self { state }
    }
}

impl NamedService for TraceService {
    const NAME: &'static str = SERVICE;
}

const fn code(grpc: GrpcCode) -> Code {
    match grpc {
        GrpcCode::InvalidArgument => Code::InvalidArgument,
        GrpcCode::PermissionDenied => Code::PermissionDenied,
        GrpcCode::ResourceExhausted => Code::ResourceExhausted,
        GrpcCode::Unimplemented => Code::Unimplemented,
        GrpcCode::Unavailable => Code::Unavailable,
        GrpcCode::Unauthenticated => Code::Unauthenticated,
        GrpcCode::DataLoss => Code::DataLoss,
    }
}

/// A gRPC status for an error category, with `RetryInfo` when retryable.
fn status(error_code: ErrorCode, message: &str) -> Status {
    let (_, grpc, retry) = otlp_status(error_code);
    grpc_status(grpc, message, retry)
}

fn grpc_status(grpc: GrpcCode, message: &str, retry: bool) -> Status {
    let details = grpc_status_details(grpc, message, retry.then_some(RETRY_AFTER));
    Status::with_details(code(grpc), message, Bytes::from(details))
}

fn ingest_status(err: &IngestError) -> Status {
    if matches!(err, IngestError::UnsupportedEncoding) {
        return grpc_status(GrpcCode::Unimplemented, &err.to_string(), false);
    }
    let error_code = err.error_code();
    if matches!(error_code, ErrorCode::Internal | ErrorCode::Unavailable) {
        tracing::warn!(error = %err, "an OTLP gRPC export failed");
    } else {
        tracing::debug!(error = %err, "an OTLP gRPC export was refused");
    }
    status(error_code, &err.to_string())
}

fn auth_status(err: AuthError) -> Status {
    status(err.error_code(), &err.to_string())
}

fn metadata<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The workspace metadata: absent, or text (refused otherwise, as over
/// HTTP, never read as absent).
fn workspace_metadata(headers: &HeaderMap) -> Result<Option<&str>, AuthError> {
    headers
        .get(OtlpApi::WORKSPACE_HEADER)
        .map(|value| {
            value
                .to_str()
                .map_err(|_| AuthError::InvalidWorkspaceHeader)
        })
        .transpose()
}

/// The response of a successful unary call: the message, then the
/// trailers with `grpc-status: 0`.
fn ok_response(message: &[u8]) -> http::Response<Body> {
    let mut frame = Vec::with_capacity(message.len() + 5);
    frame.push(0);
    frame.extend_from_slice(
        &u32::try_from(message.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    frame.extend_from_slice(message);
    let mut trailers = HeaderMap::new();
    trailers.insert(Status::GRPC_STATUS, HeaderValue::from_static("0"));
    let frames = stream::iter([
        Ok::<_, Infallible>(Frame::data(Bytes::from(frame))),
        Ok(Frame::trailers(trailers)),
    ]);
    let mut response = http::Response::new(Body::new(StreamBody::new(frames)));
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/grpc"),
    );
    response
}

async fn export(state: AppState, request: http::Request<Body>) -> Result<Vec<u8>, Status> {
    let Some(ingest) = state.ingest() else {
        return Err(status(
            ErrorCode::Unavailable,
            "this orrery process does not serve OTLP ingest",
        ));
    };
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    let credential = OtlpApi::credential(headers).map_err(auth_status)?;
    let tenant = state
        .auth()
        .authenticate::<OtlpApi>(
            credential
                .as_ref()
                .map(crate::auth::surface::PresentedKey::expose),
            workspace_metadata(headers).map_err(auth_status)?,
        )
        .await
        .map_err(auth_status)?;
    let request = OtlpRequest {
        info: RequestInfo {
            scope: *tenant.scope(),
            job_trace: None,
            path: EXPORT_PATH,
            content_type: metadata(headers, http::header::CONTENT_TYPE.as_str()),
            content_encoding: metadata(headers, "grpc-encoding"),
            content_length: None,
        },
        transport: OtlpTransport::Grpc,
        project: headers
            .get(super::http::PROJECT_HEADER)
            .map(HeaderValue::as_bytes),
    };
    let outcome = ingest
        .otlp(request, BodyDataStream::new(body))
        .await
        .map_err(|err| ingest_status(&err))?;
    Ok(export_response(&outcome, OtlpFormat::Protobuf))
}

impl tower::Service<http::Request<Body>> for TraceService {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let state = self.state.clone();
        let id = crate::observe::request_id(request.headers());
        let span = tracing::info_span!(
            "grpc_request",
            request_id = %id.to_str().unwrap_or_default(),
            path = %request.uri().path(),
        );
        Box::pin(
            async move {
                let mut response = if request.uri().path() == EXPORT_PATH {
                    match export(state, request).await {
                        Ok(message) => ok_response(&message),
                        Err(status) => status.into_http(),
                    }
                } else {
                    Status::unimplemented("unknown method").into_http()
                };
                response
                    .headers_mut()
                    .insert(crate::observe::REQUEST_ID, id);
                Ok(response)
            }
            .instrument(span),
        )
    }
}

/// Serves OTLP/gRPC on `listener` until `shutdown` resolves, then lets
/// the calls in flight finish.
pub async fn serve<F>(
    listener: TcpListener,
    state: AppState,
    shutdown: F,
) -> Result<(), tonic::transport::Error>
where
    F: Future<Output = ()> + Send,
{
    tonic::transport::Server::builder()
        .add_service(TraceService::new(state))
        .serve_with_incoming_shutdown(
            TcpIncoming::from(listener).with_nodelay(Some(true)),
            shutdown,
        )
        .await
}
