//! What OTLP endpoints answer: `ExportTraceServiceResponse` (with partial
//! success) and the `google.rpc.Status` of errors, in the request's
//! encoding (OTLP specification, "OTLP/HTTP Response" and "OTLP/gRPC
//! Response").

use std::time::Duration;

use prost::Message as _;
use serde_json::json;

use super::OtlpFormat;
use super::proto::{
    ExportTracePartialSuccess, ExportTraceServiceResponse, ProtoAny, ProtoDuration, RetryInfo,
    RpcStatus,
};
use crate::pipeline::OtlpOutcome;

/// A gRPC status code (`google.rpc.Code`), as the OTLP status bodies and
/// gRPC trailers carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum GrpcCode {
    /// The client sent something it should not retry as is.
    InvalidArgument = 3,
    /// The caller may not act in the workspace.
    PermissionDenied = 7,
    /// The request is larger than the server accepts.
    ResourceExhausted = 8,
    /// The server does not support what the request asks for (an
    /// encoding).
    Unimplemented = 12,
    /// The server is overloaded or a store is unavailable; retry.
    Unavailable = 14,
    /// The request has no valid credentials.
    Unauthenticated = 16,
    /// Stored data the request needs is corrupt (a blob that fails its
    /// integrity check); a retry reads the same bytes.
    DataLoss = 15,
}

impl GrpcCode {
    /// The code's number.
    pub const fn number(self) -> i32 {
        self as i32
    }
}

/// The `type_url` of `google.rpc.RetryInfo`.
const RETRY_INFO_TYPE: &str = "type.googleapis.com/google.rpc.RetryInfo";

/// The response to an accepted export: empty when every span was
/// stored, else with `partial_success` saying how many were not, and why.
pub fn export_response(outcome: &OtlpOutcome, format: OtlpFormat) -> Vec<u8> {
    let partial = (outcome.rejected > 0).then(|| ExportTracePartialSuccess {
        rejected_spans: i64::try_from(outcome.rejected).unwrap_or(i64::MAX),
        error_message: outcome.message.clone().unwrap_or_default(),
    });
    match format {
        OtlpFormat::Protobuf => ExportTraceServiceResponse {
            partial_success: partial,
        }
        .encode_to_vec(),
        OtlpFormat::Json => {
            let body = match partial {
                // 64-bit integers are decimal strings in OTLP/JSON.
                Some(partial) => json!({"partialSuccess": {
                    "rejectedSpans": partial.rejected_spans.to_string(),
                    "errorMessage": partial.error_message,
                }}),
                None => json!({}),
            };
            body.to_string().into_bytes()
        }
    }
}

/// The `google.rpc.Status` of an error, with `RetryInfo` when the client
/// should retry after `retry_after`.
fn status(code: GrpcCode, message: &str, retry_after: Option<Duration>) -> RpcStatus {
    let details = retry_after
        .map(|delay| ProtoAny {
            type_url: RETRY_INFO_TYPE.to_owned(),
            value: RetryInfo {
                retry_delay: Some(ProtoDuration {
                    seconds: i64::try_from(delay.as_secs()).unwrap_or(i64::MAX),
                    nanos: i32::try_from(delay.subsec_nanos()).unwrap_or(0),
                }),
            }
            .encode_to_vec(),
        })
        .into_iter()
        .collect();
    RpcStatus {
        code: code.number(),
        message: message.to_owned(),
        details,
    }
}

/// The body of an OTLP/HTTP error response.
pub fn status_body(
    code: GrpcCode,
    message: &str,
    retry_after: Option<Duration>,
    format: OtlpFormat,
) -> Vec<u8> {
    let status = status(code, message, retry_after);
    match format {
        OtlpFormat::Protobuf => status.encode_to_vec(),
        OtlpFormat::Json => json!({"code": status.code, "message": status.message})
            .to_string()
            .into_bytes(),
    }
}

/// The `grpc-status-details-bin` of a gRPC error: the encoded
/// `google.rpc.Status`, with `RetryInfo` when retryable.
pub fn grpc_status_details(
    code: GrpcCode,
    message: &str,
    retry_after: Option<Duration>,
) -> Vec<u8> {
    status(code, message, retry_after).encode_to_vec()
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse as Reference;

    use super::*;

    #[test]
    fn export_responses_carry_partial_success() {
        let full = OtlpOutcome {
            accepted: 3,
            rejected: 0,
            message: None,
        };
        assert!(export_response(&full, OtlpFormat::Protobuf).is_empty());
        assert_eq!(export_response(&full, OtlpFormat::Json), b"{}");
        let partial = OtlpOutcome {
            accepted: 1,
            rejected: 2,
            message: Some("2 of 3 spans rejected: invalid trace id (2)".into()),
        };
        let decoded =
            Reference::decode(export_response(&partial, OtlpFormat::Protobuf).as_slice()).unwrap();
        let success = decoded.partial_success.unwrap();
        assert_eq!(success.rejected_spans, 2);
        assert!(success.error_message.contains("invalid trace id"));
        let json: serde_json::Value =
            serde_json::from_slice(&export_response(&partial, OtlpFormat::Json)).unwrap();
        assert_eq!(json["partialSuccess"]["rejectedSpans"], "2");
    }

    #[test]
    fn statuses_carry_their_code_and_retry_delay() {
        let body = status_body(
            GrpcCode::Unavailable,
            "busy",
            Some(Duration::from_secs(1)),
            OtlpFormat::Protobuf,
        );
        let status = RpcStatus::decode(body.as_slice()).unwrap();
        assert_eq!((status.code, status.message.as_str()), (14, "busy"));
        assert_eq!(status.details[0].type_url, RETRY_INFO_TYPE);
        let retry = RetryInfo::decode(status.details[0].value.as_slice()).unwrap();
        assert_eq!(retry.retry_delay.unwrap().seconds, 1);
        let json: serde_json::Value = serde_json::from_slice(&status_body(
            GrpcCode::InvalidArgument,
            "bad",
            None,
            OtlpFormat::Json,
        ))
        .unwrap();
        assert_eq!(json, json!({"code": 3, "message": "bad"}));
        assert_eq!(
            grpc_status_details(GrpcCode::Unauthenticated, "no key", None),
            RpcStatus {
                code: 16,
                message: "no key".into(),
                details: vec![]
            }
            .encode_to_vec()
        );
    }
}
