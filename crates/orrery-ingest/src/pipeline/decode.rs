//! Step 2: decoding a request's operations (CPU-bound; runs on the
//! blocking pool).
//!
//! Each operation object becomes a [`Candidate`]: its head, the fields of
//! its event (payloads as canonical text) and its draft placement. An
//! operation that cannot be decoded is [`Dropped`] with its reason.

use orrery_core::feedback::NewFeedback;
use orrery_core::ids::RunId;
use orrery_core::run::{Attachment, RunFields};
use serde_json::{Map, Value};

use crate::body::{self, BodyLimits, ContentEncoding};
use crate::error::{IngestError, RejectReason};
use crate::json;
use crate::langsmith::batch::{parse_batch, parse_single};
use crate::langsmith::feedback::decode_feedback;
use crate::langsmith::fields::{OpHead, normalize};
use crate::langsmith::identity::{self, Draft};
use crate::langsmith::multipart::MultipartRequest;
use crate::langsmith::op::{OpError, OpKind, RunOp};

/// One decoded operation.
pub(super) struct Candidate {
    /// Its position among the request's operations.
    pub index: u32,
    /// What identifies and places it.
    pub head: OpHead,
    /// The fields its event provides.
    pub fields: RunFields,
    /// How it is placed in its trace.
    pub draft: Draft,
    /// Attachments sent with it.
    pub attachments: Vec<Attachment>,
}

/// An operation or part that is dropped.
pub(super) struct Dropped {
    /// Why.
    pub reason: RejectReason,
    /// The run it named, if any.
    pub run_id: Option<RunId>,
    /// The invalid field, for the log line (and the 422 of a single
    /// operation).
    pub detail: Option<OpError>,
}

impl Dropped {
    pub(super) const fn new(reason: RejectReason, run_id: Option<RunId>) -> Self {
        Self {
            reason,
            run_id,
            detail: None,
        }
    }

    fn invalid(err: OpError, run_id: Option<RunId>) -> Self {
        Self {
            reason: RejectReason::of(&err),
            run_id,
            detail: Some(err),
        }
    }
}

/// A decoded request.
#[derive(Default)]
pub(super) struct Decoded {
    /// The usable operations.
    pub candidates: Vec<Candidate>,
    /// The dropped operations and parts.
    pub dropped: Vec<Dropped>,
    /// Feedback entries (multipart only).
    pub feedback: Vec<NewFeedback>,
    /// Number of operations: the size of the request's `seq` block.
    pub operations: u32,
}

/// Decodes one operation object.
fn candidate(
    index: u32,
    kind: OpKind,
    object: Map<String, Value>,
    known_id: Option<RunId>,
    id_wins: bool,
    attachments: Vec<Attachment>,
) -> Result<Candidate, Dropped> {
    let op = RunOp::decode(kind, object, known_id, id_wins)
        .map_err(|e| Dropped::invalid(e, known_id))?;
    let run_id = op.id;
    let (head, fields) = normalize(op);
    let draft = identity::draft(&head).map_err(|e| Dropped::invalid(e, Some(run_id)))?;
    Ok(Candidate {
        index,
        head,
        fields,
        draft,
        attachments,
    })
}

/// Merges an operation's field parts into its main part. A field part
/// that is not JSON drops the operation.
fn with_fields(
    mut main: Map<String, Value>,
    fields: Vec<(&'static str, bytes::Bytes)>,
) -> Result<Map<String, Value>, RejectReason> {
    for (field, bytes) in fields {
        let value = json::parse(&bytes).map_err(|_| RejectReason::InvalidJson)?;
        main.insert(field.to_owned(), value);
    }
    Ok(main)
}

/// The operations and feedback of a multipart body.
pub(super) fn decode_multipart(request: MultipartRequest) -> Decoded {
    let mut decoded = Decoded {
        operations: u32::try_from(request.ops.len()).unwrap_or(u32::MAX),
        ..Decoded::default()
    };
    for (reason, run_id) in request.dropped {
        decoded.dropped.push(Dropped::new(reason, run_id));
    }
    for op in request.ops {
        let object = op.main.and_then(|main| with_fields(main, op.fields));
        let result = object
            .map_err(|reason| Dropped::new(reason, Some(op.run_id)))
            .and_then(|object| {
                candidate(
                    op.index,
                    op.kind,
                    object,
                    Some(op.run_id),
                    false,
                    op.attachments,
                )
            });
        match result {
            Ok(candidate) => decoded.candidates.push(candidate),
            Err(dropped) => decoded.dropped.push(dropped),
        }
    }
    for (id, bytes) in request.feedback {
        let entry = match json::parse(&bytes) {
            Ok(Value::Object(object)) => decode_feedback(object, Some(id)).ok(),
            _ => None,
        };
        match entry {
            Some(entry) => decoded.feedback.push(entry),
            None => decoded
                .dropped
                .push(Dropped::new(RejectReason::InvalidFeedback, None)),
        }
    }
    decoded
}

/// The operations of a `/runs/batch` body.
pub(super) fn decode_batch(
    raw: &[u8],
    encoding: ContentEncoding,
    limits: BodyLimits,
) -> Result<Decoded, IngestError> {
    let body = body::decode_all(raw, encoding, limits)?;
    let ops = parse_batch(&body)?;
    drop(body);
    let mut decoded = Decoded {
        operations: u32::try_from(ops.len()).map_err(|_| IngestError::Invalid("too many runs"))?,
        ..Decoded::default()
    };
    for (index, (kind, object)) in (0_u32..).zip(ops) {
        let result = object
            .map_err(|reason| Dropped::new(reason, None))
            .and_then(|object| candidate(index, kind, object, None, false, Vec::new()));
        match result {
            Ok(candidate) => decoded.candidates.push(candidate),
            Err(dropped) => decoded.dropped.push(dropped),
        }
    }
    Ok(decoded)
}

/// The operation of a `POST /runs` (`path_id` `None`) or
/// `PATCH /runs/{id}` body; an invalid one is an error.
pub(super) fn decode_single(
    raw: &[u8],
    encoding: ContentEncoding,
    limits: BodyLimits,
    kind: OpKind,
    path_id: Option<RunId>,
) -> Result<Candidate, IngestError> {
    let body = body::decode_all(raw, encoding, limits)?;
    let object = parse_single(&body)?;
    drop(body);
    candidate(0, kind, object, path_id, true, Vec::new()).map_err(|dropped| match dropped.detail {
        Some(err) => IngestError::InvalidOperation(err),
        None => IngestError::Internal("an operation was dropped without a reason"),
    })
}
