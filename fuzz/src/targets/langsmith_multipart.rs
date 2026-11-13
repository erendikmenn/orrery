//! F-01: `/runs/multipart` bodies, part by part.
//!
//! Every part is accounted for: it is an operation, a field or attachment
//! of one, feedback, or a counted drop. Operations never exceed what the
//! request's boundaries can hold, and a limit stops the read. The same
//! body in other chunks reads the same.

use std::time::Duration;

use arbitrary::Unstructured;
use bytes::Bytes;
use futures_util::stream;
use memchr::memmem;
use orrery_blob::BlobStore;
use orrery_core::ids::{RequestId, WorkspaceId, WorkspaceScope};
use orrery_ingest::IngestError;
use orrery_ingest::budget::MemoryBudget;
use orrery_ingest::json;
use orrery_ingest::langsmith::feedback::decode_feedback;
use orrery_ingest::langsmith::fields::normalize;
use orrery_ingest::langsmith::identity::draft;
use orrery_ingest::langsmith::multipart::{
    AttachmentSink, MultipartRequest, PartLimits, read_multipart,
};
use orrery_ingest::langsmith::op::RunOp;
use serde_json::Value;

pub const BOUNDARY: &str = "orrery-fuzz";
/// Generous on purpose: only the limit runs below hit a limit.
const LIMITS: PartLimits = PartLimits {
    max_operations: 100_000,
    max_parts: 100_000,
    max_decoded: 256 * 1024 * 1024,
};

async fn read(
    body: &[u8],
    chunk: usize,
    limits: PartLimits,
) -> Result<MultipartRequest, IngestError> {
    let blob = BlobStore::in_memory();
    let scope = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::nil()));
    let sink = AttachmentSink {
        blob: &blob,
        scope,
        request_id: RequestId::from_uuid(uuid::Uuid::nil()),
        limit: 1024 * 1024,
        forbidden: false,
    };
    let budget = MemoryBudget::new(256 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();
    let chunks: Vec<Result<Bytes, IngestError>> = body
        .chunks(chunk.max(1))
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    read_multipart(
        stream::iter(chunks),
        BOUNDARY,
        &sink,
        limits,
        &mut reservation,
        0,
    )
    .await
}

/// What a read comes to, for comparing two reads of one body.
fn summary(request: &MultipartRequest) -> impl PartialEq + std::fmt::Debug {
    let ops: Vec<_> = request
        .ops
        .iter()
        .map(|op| {
            let fields: Vec<_> = op.fields.iter().map(|(name, bytes)| (*name, bytes.clone())).collect();
            (op.kind, op.run_id, op.main.clone(), fields, op.attachments.len())
        })
        .collect();
    (ops, request.feedback.clone(), request.dropped.clone(), request.parts)
}

fn decode(request: MultipartRequest) {
    for op in request.ops {
        let Ok(mut main) = op.main else { continue };
        for (name, bytes) in op.fields {
            if let Ok(value) = json::parse(&bytes) {
                main.insert(name.to_owned(), value);
            }
        }
        if let Ok(run) = RunOp::decode(op.kind, main, Some(op.run_id), false) {
            assert_eq!(run.id, op.run_id);
            let (head, _) = normalize(run);
            let _ = draft(&head);
        }
    }
    for (id, bytes) in request.feedback {
        if let Ok(Value::Object(object)) = json::parse(&bytes)
            && let Ok(feedback) = decode_feedback(object, Some(id))
        {
            assert_eq!(feedback.id, id);
        }
    }
}

async fn check(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let chunk = usize::from(u.arbitrary::<u8>().unwrap_or(0)) + 1;
    let body = u.take_rest();
    let whole = read(body, body.len(), LIMITS).await;
    let chunked = read(body, chunk, LIMITS).await;
    let Ok(request) = whole else {
        assert!(chunked.is_err(), "only the chunked read succeeded");
        return;
    };
    match &chunked {
        Ok(chunked) => assert_eq!(summary(chunked), summary(&request)),
        Err(err) => panic!("only the whole read succeeded: {err:?}"),
    }

    let delimiter = format!("--{BOUNDARY}");
    let delimiters = memmem::find_iter(body, delimiter.as_bytes()).count();
    let operations = request.ops.len() + request.feedback.len();
    assert!(operations <= request.parts);
    assert!(request.parts <= delimiters, "{} parts", request.parts);
    let held: usize = request
        .ops
        .iter()
        .map(|op| 1 + op.fields.len() + op.attachments.len())
        .sum();
    assert_eq!(
        held + request.feedback.len() + request.dropped.len(),
        request.parts,
        "a part went uncounted"
    );

    if operations > 0 {
        let limits = PartLimits {
            max_operations: operations - 1,
            ..LIMITS
        };
        let refused = read(body, body.len(), limits).await;
        assert!(matches!(refused, Err(IngestError::TooManyOperations { .. })));
    }
    let limits = PartLimits {
        max_parts: request.parts - 1,
        ..LIMITS
    };
    let refused = read(body, body.len(), limits).await;
    assert!(matches!(refused, Err(IngestError::TooManyParts { .. })));
    decode(request);
}

pub fn run(data: &[u8]) {
    crate::block_on(check(data));
}
