//! Reading `POST /runs/multipart` bodies (`docs/contracts/langsmith-compat.md`
//! section 4.4).
//!
//! The decoded body is parsed as a stream, part by part:
//!
//! - `post.{id}` / `patch.{id}`: an operation's main part, decoded at
//!   once (it is small, and its start time places the run's
//!   attachments);
//! - `post.{id}.{field}` / `patch.{id}.{field}`: one field of the latest
//!   operation of that kind and run, kept as bytes until the request is
//!   decoded on the blocking pool;
//! - `attachment.{id}.{name}`: streamed straight to the blob store, under
//!   the latest operation of the run;
//! - `feedback.{id}`: a feedback object, kept as bytes.
//!
//! A field part or attachment whose operation has no main part before it
//! is dropped, and so is a part with a name of no known form. JSON parts
//! are charged to the request's memory reservation, with what decoding
//! them takes; attachments never are, since they are not held.

use std::collections::HashMap;

use bytes::{Bytes, BytesMut};
use futures_util::Stream;
use orrery_blob::BlobStore;
use orrery_core::dotted_order::DottedOrder;
use orrery_core::ids::{EventId, FeedbackId, ProjectId, RequestId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::{Attachment, RunIdentity};
use orrery_core::time::Timestamp;
use serde_json::{Map, Value};

use crate::budget::Reservation;
use crate::error::{IngestError, RejectReason};
use crate::json;
use crate::langsmith::op::{OpKind, timestamp};
use crate::parts::{Part, Parts};
use crate::shape::{JsonText, OPERATION_BYTES, attachment_bytes};

/// The longest attachment name accepted.
pub const MAX_ATTACHMENT_NAME_BYTES: usize = 1_024;

/// The fields an operation may send as separate parts.
const FIELD_PARTS: [&str; 6] = [
    "inputs",
    "outputs",
    "events",
    "extra",
    "error",
    "serialized",
];

/// What a part's name says it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartName<'a> {
    /// `post.{id}` or `patch.{id}`.
    Main(OpKind, RunId),
    /// `post.{id}.{field}` or `patch.{id}.{field}`.
    Field(OpKind, RunId, &'static str),
    /// `attachment.{id}.{name}`.
    Attachment(RunId, &'a str),
    /// `feedback.{id}`.
    Feedback(FeedbackId),
}

impl<'a> PartName<'a> {
    /// Parses a part name; `None` for a name of no known form.
    pub fn parse(name: &'a str) -> Option<Self> {
        let (prefix, rest) = name.split_once('.')?;
        let (id, suffix) = match rest.split_once('.') {
            Some((id, suffix)) => (id, Some(suffix)),
            None => (rest, None),
        };
        let uuid = uuid::Uuid::try_parse(id).ok()?;
        let kind = match prefix {
            "post" => Some(OpKind::Post),
            "patch" => Some(OpKind::Patch),
            _ => None,
        };
        match (prefix, kind, suffix) {
            (_, Some(kind), None) => Some(Self::Main(kind, RunId::from_uuid(uuid))),
            (_, Some(kind), Some(field)) => FIELD_PARTS
                .iter()
                .find(|known| **known == field)
                .map(|field| Self::Field(kind, RunId::from_uuid(uuid), field)),
            ("attachment", None, Some(name)) => valid_attachment_name(name)
                .then_some(Self::Attachment(RunId::from_uuid(uuid), name)),
            ("feedback", None, None) => Some(Self::Feedback(FeedbackId::from_uuid(uuid))),
            _ => None,
        }
    }
}

fn valid_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ATTACHMENT_NAME_BYTES
        && !name.contains('.')
        && !name.chars().any(char::is_control)
}

/// The parts of one operation, in the order of the main parts.
#[derive(Debug)]
pub struct OpParts {
    /// The operation's position among the request's operations.
    pub index: u32,
    /// Create or update.
    pub kind: OpKind,
    /// The run.
    pub run_id: RunId,
    /// The main part as a JSON object, or why it is unusable.
    pub main: Result<Map<String, Value>, RejectReason>,
    /// Field parts, as received.
    pub fields: Vec<(&'static str, Bytes)>,
    /// Attachments stored for the run under this operation.
    pub attachments: Vec<Attachment>,
    /// The start time the main part names, which places attachments.
    start_time: Option<Timestamp>,
}

/// A multipart body, read.
#[derive(Debug, Default)]
pub struct MultipartRequest {
    /// The operations.
    pub ops: Vec<OpParts>,
    /// Feedback parts, as received.
    pub feedback: Vec<(FeedbackId, Bytes)>,
    /// Parts dropped while reading, with the run they named (if any).
    pub dropped: Vec<(RejectReason, Option<RunId>)>,
    /// Number of parts.
    pub parts: usize,
}

/// How many operations and parts a request may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartLimits {
    /// Operations: `post`, `patch` and `feedback` main parts.
    pub max_operations: usize,
    /// Parts of any kind.
    pub max_parts: usize,
    /// The most bytes the body may decode to, which caps what its JSON
    /// parts are charged ([`decoding_bytes`]).
    pub max_decoded: usize,
}

/// Memory one part of any kind takes while the request is read, besides
/// its bytes: its entry among its operation's fields or attachments, or
/// among the dropped parts.
pub const PART_BYTES: usize = 256;

/// Where a request's attachments go.
#[derive(Clone, Debug)]
pub struct AttachmentSink<'a> {
    /// The blob store.
    pub blob: &'a BlobStore,
    /// The request's workspace.
    pub scope: WorkspaceScope,
    /// The request, whose id derives the event ids in attachment keys.
    pub request_id: RequestId,
    /// The largest attachment.
    pub limit: u64,
    /// Whether the request may carry no attachment (a job key's: ADR 0014).
    /// Its first attachment part refuses the request before a byte of it
    /// is stored.
    pub forbidden: bool,
}

/// The start time a main part names, without decoding the operation:
/// its `dotted_order`'s, else its `start_time` field.
fn start_time_of(main: &Map<String, Value>) -> Option<Timestamp> {
    match main.get("dotted_order") {
        Some(Value::String(text)) => DottedOrder::parse(text).ok().map(|d| d.start_time()),
        _ => main.get("start_time").and_then(timestamp),
    }
}

fn multipart_error(err: multer::Error) -> IngestError {
    match err {
        multer::Error::StreamReadFailed(inner) => match inner.downcast::<IngestError>() {
            Ok(err) => *err,
            Err(_) => IngestError::BodyRead,
        },
        multer::Error::StreamSizeExceeded { limit }
        | multer::Error::FieldSizeExceeded { limit, .. } => IngestError::DecodedTooLarge {
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
        },
        _ => IngestError::Unreadable("broken multipart envelope"),
    }
}

/// Reads one JSON part, charging it to `reservation` on top of `held`
/// bytes: twice its bytes (the bytes and their decoded form) as they
/// arrive, then, before it is parsed, what is left of its share of the
/// request's decoding ([`crate::shape::decoding_bytes`]) and its values.
async fn read_json_part(
    field: &mut Part<'_>,
    reservation: &mut Reservation,
    held: &mut usize,
    text: &mut JsonText,
) -> Result<Bytes, IngestError> {
    let mut bytes = BytesMut::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        *held = held.saturating_add(chunk.len().saturating_mul(2));
        reservation.ensure(*held).await?;
        bytes.extend_from_slice(&chunk);
        tokio::task::coop::consume_budget().await;
    }
    *held = held.saturating_add(text.add(&bytes));
    charge(reservation, *held).await?;
    Ok(bytes.freeze())
}

/// Reserves `held` bytes; more than the whole budget is a request that
/// expands too much.
async fn charge(reservation: &mut Reservation, held: usize) -> Result<(), IngestError> {
    match reservation.ensure(held).await {
        Err(IngestError::BodyTooLarge { limit }) => Err(IngestError::ExpandsTooMuch { limit }),
        other => other,
    }
}

/// Discards the rest of a part.
async fn drain(field: &mut Part<'_>) -> Result<(), IngestError> {
    while field.chunk().await.map_err(multipart_error)?.is_some() {
        tokio::task::coop::consume_budget().await;
    }
    Ok(())
}

/// Streams an attachment part to the blob store.
async fn store_attachment(
    field: &mut Part<'_>,
    sink: &AttachmentSink<'_>,
    op: &OpParts,
    start_time: Timestamp,
    name: &str,
) -> Result<Attachment, IngestError> {
    // The key names the workspace, the start date, the run and the
    // operation's event; the project and trace are not part of it.
    let key_identity = RunIdentity {
        workspace_id: sink.scope.workspace_id(),
        project_id: ProjectId::from_uuid(uuid::Uuid::nil()),
        trace_id: TraceId::from_uuid(op.run_id.as_uuid()),
        run_id: op.run_id,
        start_time,
    };
    let part_index =
        u32::try_from(field.index()).map_err(|_| IngestError::Invalid("too many parts"))?;
    let content_type = field.attachment_content_type().ok_or(IngestError::Invalid(
        "an attachment's content type is too long",
    ))?;
    let mut writer = sink.blob.run_attachment_writer(
        &key_identity,
        EventId::derive(sink.request_id, op.index),
        part_index,
        sink.limit,
    )?;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                if let Err(err) = writer.write(chunk).await {
                    writer.abort().await;
                    return Err(err.into());
                }
            }
            Ok(None) => break,
            Err(err) => {
                writer.abort().await;
                return Err(multipart_error(err));
            }
        }
    }
    Ok(writer.finish(name, content_type).await?)
}

/// Stores an attachment part under `op`, the latest operation of its run;
/// the reason it is dropped instead, if it is: its operation has no usable
/// main part or start time, or its content type is longer than its signed
/// URLs carry.
async fn attachment_part(
    field: &mut Part<'_>,
    sink: &AttachmentSink<'_>,
    op: Option<&mut OpParts>,
    name: &str,
) -> Result<Option<RejectReason>, IngestError> {
    let placed = op
        .filter(|op| op.main.is_ok())
        .and_then(|op| op.start_time.map(|start| (op, start)));
    let dropped = if field.attachment_content_type().is_none() {
        RejectReason::InvalidPart
    } else if let Some((op, start_time)) = placed {
        let stored = store_attachment(field, sink, op, start_time, name).await?;
        op.attachments.push(stored);
        return Ok(None);
    } else {
        RejectReason::MissingMainPart
    };
    drain(field).await?;
    Ok(Some(dropped))
}

/// Reads a multipart body with `boundary` from the decoded `body`,
/// storing attachments through `sink`, within `limits`. `held` is what
/// the request's reservation already holds (its raw body); every part
/// adds [`PART_BYTES`], every operation [`OPERATION_BYTES`].
pub async fn read_multipart<S>(
    body: S,
    boundary: &str,
    sink: &AttachmentSink<'_>,
    limits: PartLimits,
    reservation: &mut Reservation,
    mut held: usize,
) -> Result<MultipartRequest, IngestError>
where
    S: Stream<Item = Result<Bytes, IngestError>> + Send + 'static,
{
    let mut multipart = Parts::new(body, boundary.to_owned());
    let mut request = MultipartRequest::default();
    // The latest operation of a kind and run, and of a run.
    let mut latest: HashMap<(OpKind, RunId), usize> = HashMap::new();
    let mut latest_of_run: HashMap<RunId, usize> = HashMap::new();
    let mut operations: usize = 0;
    let mut text = JsonText::new(limits.max_decoded);
    while let Some(mut field) = multipart.next_part().await.map_err(multipart_error)? {
        request.parts += 1;
        if request.parts > limits.max_parts {
            return Err(IngestError::TooManyParts {
                limit: limits.max_parts,
            });
        }
        let name = field.name().map(str::to_owned).unwrap_or_default();
        let part = PartName::parse(&name);
        let operation = matches!(part, Some(PartName::Main(..) | PartName::Feedback(_)));
        if operation {
            operations += 1;
            if operations > limits.max_operations {
                return Err(IngestError::TooManyOperations {
                    limit: limits.max_operations,
                });
            }
        }
        held = held
            .saturating_add(PART_BYTES)
            .saturating_add(if operation { OPERATION_BYTES } else { 0 });
        charge(reservation, held).await?;
        match part {
            Some(PartName::Main(kind, run_id)) => {
                let bytes = read_json_part(&mut field, reservation, &mut held, &mut text).await?;
                let main = match json::parse(&bytes) {
                    Ok(Value::Object(map)) => Ok(map),
                    Ok(_) => Err(RejectReason::InvalidJson),
                    Err(err) => Err(RejectReason::of_json(&err)),
                };
                let index = u32::try_from(request.ops.len())
                    .map_err(|_| IngestError::Invalid("too many operations"))?;
                let position = request.ops.len();
                request.ops.push(OpParts {
                    index,
                    kind,
                    run_id,
                    start_time: main.as_ref().ok().and_then(start_time_of),
                    main,
                    fields: Vec::new(),
                    attachments: Vec::new(),
                });
                latest.insert((kind, run_id), position);
                latest_of_run.insert(run_id, position);
            }
            Some(PartName::Field(kind, run_id, field_name)) => {
                let bytes = read_json_part(&mut field, reservation, &mut held, &mut text).await?;
                match latest
                    .get(&(kind, run_id))
                    .and_then(|&position| request.ops.get_mut(position))
                {
                    Some(op) => op.fields.push((field_name, bytes)),
                    None => request
                        .dropped
                        .push((RejectReason::MissingMainPart, Some(run_id))),
                }
            }
            Some(PartName::Attachment(_, _)) if sink.forbidden => {
                return Err(IngestError::Forbidden("attachments"));
            }
            Some(PartName::Attachment(run_id, attachment)) => {
                held = held.saturating_add(attachment_bytes(
                    attachment.len(),
                    field.attachment_content_type().map_or(0, |text| text.len()),
                ));
                charge(reservation, held).await?;
                let op = latest_of_run
                    .get(&run_id)
                    .and_then(|&position| request.ops.get_mut(position));
                if let Some(dropped) = attachment_part(&mut field, sink, op, attachment).await? {
                    request.dropped.push((dropped, Some(run_id)));
                }
            }
            Some(PartName::Feedback(id)) => {
                let bytes = read_json_part(&mut field, reservation, &mut held, &mut text).await?;
                request.feedback.push((id, bytes));
            }
            None => {
                drain(&mut field).await?;
                request.dropped.push((RejectReason::InvalidPart, None));
            }
        }
    }
    if request.parts == 0 {
        return Err(IngestError::Invalid("the batch is empty"));
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::stream;
    use orrery_core::ids::WorkspaceId;

    use super::*;
    use crate::budget::MemoryBudget;

    const RUN: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
    const DOTTED: &str = "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de";

    #[test]
    fn part_names_follow_the_sdks() {
        let run: RunId = RUN.parse().unwrap();
        assert_eq!(
            PartName::parse(&format!("post.{RUN}")),
            Some(PartName::Main(OpKind::Post, run))
        );
        assert_eq!(
            PartName::parse(&format!("patch.{RUN}.outputs")),
            Some(PartName::Field(OpKind::Patch, run, "outputs"))
        );
        assert_eq!(
            PartName::parse(&format!("attachment.{RUN}.image")),
            Some(PartName::Attachment(run, "image"))
        );
        assert!(matches!(
            PartName::parse(&format!("feedback.{RUN}")),
            Some(PartName::Feedback(_))
        ));
        for bad in [
            "post",
            "post.not-a-uuid",
            &format!("post.{RUN}.unknown"),
            &format!("attachment.{RUN}"),
            &format!("attachment.{RUN}.a.b"),
            &format!("attachment.{RUN}."),
            &format!("feedback.{RUN}.x"),
            &format!("other.{RUN}"),
            "",
        ] {
            assert_eq!(PartName::parse(bad), None, "{bad}");
        }
    }

    fn part(name: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "--B\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"blob\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(body);
        out.extend_from_slice(b"\r\n");
        out
    }

    async fn read(body: Vec<u8>, blob: &BlobStore) -> Result<MultipartRequest, IngestError> {
        let budget = MemoryBudget::new(64 << 20, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let sink = AttachmentSink {
            blob,
            scope,
            request_id: RequestId::new_v7(),
            limit: 1 << 20,
            forbidden: false,
        };
        let chunks: Vec<Result<Bytes, IngestError>> = body
            .chunks(7)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        read_multipart(
            stream::iter(chunks),
            "B",
            &sink,
            LIMITS,
            &mut reservation,
            0,
        )
        .await
    }

    const LIMITS: PartLimits = PartLimits {
        max_operations: 1_000,
        max_parts: 8_000,
        max_decoded: 256 * 1024 * 1024,
    };

    /// The bytes of a JSON part are not what decoding it takes: a part of
    /// invalid UTF-8 is three times its size as text, and is charged for
    /// that text's copies before it is parsed.
    #[tokio::test]
    async fn json_parts_are_charged_what_decoding_them_takes() {
        let blob = BlobStore::in_memory();
        let sink = AttachmentSink {
            blob: &blob,
            scope: WorkspaceScope::new(WorkspaceId::new_v7()),
            request_id: RequestId::new_v7(),
            limit: 1 << 20,
            forbidden: false,
        };
        let size = 2 * 1024 * 1024;
        let main = [b"{\"t\":\"".as_slice(), &vec![0xff; size], b"\"}"].concat();
        let mut body = part(&format!("post.{RUN}"), "application/json", &main);
        body.extend_from_slice(b"--B--\r\n");
        let budget = MemoryBudget::new(1024 * 1024 * 1024, Duration::ZERO);
        let mut reservation = budget.reservation();
        let chunks = stream::iter(vec![Ok(Bytes::from(body))]);
        read_multipart(chunks, "B", &sink, LIMITS, &mut reservation, 0)
            .await
            .unwrap();
        assert!(reservation.reserved() >= 3 * size * crate::shape::LANGSMITH_JSON_TEXT_COPIES);
    }

    #[tokio::test]
    async fn parts_are_grouped_by_operation() {
        let blob = BlobStore::in_memory();
        let other = RunId::new_v7();
        let mut body = Vec::new();
        body.extend(part(
            &format!("post.{RUN}"),
            "application/json; length=60",
            format!(r#"{{"dotted_order":"{DOTTED}","name":"a"}}"#).as_bytes(),
        ));
        body.extend(part(
            &format!("post.{RUN}.inputs"),
            "application/json",
            br#"{"q":1}"#,
        ));
        body.extend(part(
            &format!("attachment.{RUN}.image"),
            "image/png; length=3",
            b"PNG",
        ));
        body.extend(part(&format!("patch.{RUN}"), "application/json", b"{}"));
        body.extend(part(
            &format!("patch.{other}.outputs"),
            "application/json",
            b"{}",
        ));
        body.extend(part(
            &format!("attachment.{other}.x"),
            "text/plain",
            b"orphan",
        ));
        body.extend(part(
            &format!("feedback.{}", FeedbackId::new_v7()),
            "application/json",
            br#"{"key":"k"}"#,
        ));
        body.extend(part(
            &format!("post.{other}"),
            "application/json",
            b"[not json",
        ));
        body.extend(part("something.else", "text/plain", b"x"));
        body.extend_from_slice(b"--B--\r\n");

        let request = read(body, &blob).await.unwrap();
        assert_eq!(request.parts, 9);
        assert_eq!(request.ops.len(), 3);
        let post = &request.ops[0];
        assert_eq!((post.index, post.kind), (0, OpKind::Post));
        assert_eq!(post.main.as_ref().unwrap()["name"], "a");
        assert_eq!(post.fields.len(), 1);
        assert_eq!(post.fields[0].0, "inputs");
        assert_eq!(&post.fields[0].1[..], br#"{"q":1}"#);
        assert_eq!(post.attachments.len(), 1);
        let attachment = &post.attachments[0];
        assert_eq!(attachment.name, "image");
        assert_eq!(attachment.content_type, "image/png");
        assert_eq!(attachment.size_bytes, 3);
        assert!(
            attachment.blob_key.starts_with("attachments/"),
            "{}",
            attachment.blob_key
        );
        assert!(attachment.blob_key.contains("/2026/10/27/"));
        assert_eq!(request.ops[1].kind, OpKind::Patch);
        assert_eq!(request.ops[2].main, Err(RejectReason::InvalidJson));
        assert_eq!(request.feedback.len(), 1);
        assert_eq!(
            request.dropped,
            [
                (RejectReason::MissingMainPart, Some(other)),
                (RejectReason::MissingMainPart, Some(other)),
                (RejectReason::InvalidPart, None),
            ]
        );
    }

    /// CWE-863 (red-team RT-02): a job key's request is refused at its
    /// first attachment part, before a byte of it reaches the blob store.
    /// It was refused only after the whole body was read, leaving every
    /// attachment it carried stored in the job's workspace.
    #[tokio::test]
    async fn a_request_that_may_carry_no_attachment_stores_none() {
        let directory = tempfile::tempdir().unwrap();
        let url = url::Url::from_directory_path(directory.path()).unwrap();
        let blob = BlobStore::open(&url).await.unwrap();
        let attachment = part(&format!("attachment.{RUN}.x"), "text/plain", b"bytes");
        let post = part(
            &format!("post.{RUN}"),
            "application/json",
            format!(r#"{{"dotted_order":"{DOTTED}","name":"a"}}"#).as_bytes(),
        );
        for body in [
            [post.clone(), attachment.clone()].concat(),
            [attachment.clone(), post.clone()].concat(),
        ] {
            let body = [body, b"--B--\r\n".to_vec()].concat();
            let budget = MemoryBudget::new(64 << 20, Duration::ZERO);
            let mut reservation = budget.reservation();
            #[allow(clippy::disallowed_methods)]
            let scope = WorkspaceScope::new(WorkspaceId::new_v7());
            let sink = AttachmentSink {
                blob: &blob,
                scope,
                request_id: RequestId::new_v7(),
                limit: 1 << 20,
                forbidden: true,
            };
            let limits = PartLimits {
                max_operations: 10,
                max_parts: 100,
                max_decoded: 1 << 20,
            };
            let read = read_multipart(
                stream::iter(vec![Ok(Bytes::from(body))]),
                "B",
                &sink,
                limits,
                &mut reservation,
                0,
            )
            .await;
            assert!(
                matches!(read, Err(IngestError::Forbidden("attachments"))),
                "{read:?}"
            );
        }
        let stored: Vec<_> = walk(directory.path());
        assert!(stored.is_empty(), "{stored:?}");
        // The same body may store its attachment when attachments are allowed.
        let body = [post, attachment, b"--B--\r\n".to_vec()].concat();
        let request = read(body, &blob).await.unwrap();
        assert_eq!(request.ops[0].attachments.len(), 1);
        assert_eq!(walk(directory.path()).len(), 1);
    }

    fn walk(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(walk(&path));
            } else {
                files.push(path);
            }
        }
        files
    }

    #[tokio::test]
    async fn broken_envelopes_and_empty_bodies_fail_as_a_whole() {
        let blob = BlobStore::in_memory();
        assert!(matches!(
            read(b"--B--\r\n".to_vec(), &blob).await,
            Err(IngestError::Invalid(_))
        ));
        let mut truncated = part(&format!("post.{RUN}"), "application/json", b"{}");
        truncated.truncate(truncated.len() - 4);
        assert!(matches!(
            read(truncated, &blob).await,
            Err(IngestError::Unreadable(_))
        ));
    }

    #[tokio::test]
    async fn decoding_errors_surface_unchanged() {
        let blob = BlobStore::in_memory();
        let budget = MemoryBudget::new(64 << 20, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let sink = AttachmentSink {
            blob: &blob,
            scope,
            request_id: RequestId::new_v7(),
            limit: 1 << 20,
            forbidden: false,
        };
        let chunks: Vec<Result<Bytes, IngestError>> = vec![
            Ok(Bytes::from_static(b"--B\r\n")),
            Err(IngestError::DecodedTooLarge { limit: 9 }),
        ];
        assert!(matches!(
            read_multipart(
                stream::iter(chunks),
                "B",
                &sink,
                LIMITS,
                &mut reservation,
                0
            )
            .await,
            Err(IngestError::DecodedTooLarge { limit: 9 })
        ));
    }

    #[test]
    fn the_parsers_size_errors_are_decoded_too_large() {
        assert!(matches!(
            multipart_error(multer::Error::StreamSizeExceeded { limit: 7 }),
            IngestError::DecodedTooLarge { limit: 7 }
        ));
        assert!(matches!(
            multipart_error(multer::Error::FieldSizeExceeded {
                limit: 9,
                field_name: Some("post.x".to_owned()),
            }),
            IngestError::DecodedTooLarge { limit: 9 }
        ));
        assert!(matches!(
            multipart_error(multer::Error::IncompleteStream),
            IngestError::Unreadable(_)
        ));
    }

    async fn read_within(
        body: Vec<u8>,
        limits: PartLimits,
        budget_bytes: usize,
    ) -> Result<MultipartRequest, IngestError> {
        let blob = BlobStore::in_memory();
        let budget = MemoryBudget::new(budget_bytes, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let sink = AttachmentSink {
            blob: &blob,
            scope,
            request_id: RequestId::new_v7(),
            limit: 1 << 20,
            forbidden: false,
        };
        read_multipart(
            stream::iter(vec![Ok(Bytes::from(body))]),
            "B",
            &sink,
            limits,
            &mut reservation,
            0,
        )
        .await
    }

    #[tokio::test]
    async fn parts_and_operations_may_fill_their_limits_exactly() {
        let limits = PartLimits {
            max_operations: 2,
            max_parts: 3,
            max_decoded: LIMITS.max_decoded,
        };
        let (a, b, c) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
        let main = |run: RunId| part(&format!("post.{run}"), "application/json", b"{}");
        let mut body = [main(a), main(b)].concat();
        body.extend(part(&format!("post.{a}.inputs"), "application/json", b"{}"));
        let mut closed = body.clone();
        closed.extend_from_slice(b"--B--\r\n");
        let read = read_within(closed, limits, 64 << 20).await.unwrap();
        assert_eq!((read.parts, read.ops.len()), (3, 2));
        body.extend(part(
            &format!("post.{b}.outputs"),
            "application/json",
            b"{}",
        ));
        body.extend_from_slice(b"--B--\r\n");
        assert!(matches!(
            read_within(body, limits, 64 << 20).await,
            Err(IngestError::TooManyParts { limit: 3 })
        ));
        let mut three = [main(a), main(b), main(c)].concat();
        three.extend_from_slice(b"--B--\r\n");
        assert!(matches!(
            read_within(
                three,
                PartLimits {
                    max_parts: 8,
                    ..limits
                },
                64 << 20
            )
            .await,
            Err(IngestError::TooManyOperations { limit: 2 })
        ));
    }

    #[tokio::test]
    async fn a_part_is_charged_for_the_values_it_parses_into() {
        // 6,000 values: 12 KB of text, 768,000 bytes once parsed.
        let values = format!("[{}0]", "0,".repeat(5_999));
        let mut body = part(
            &format!("post.{RUN}.inputs"),
            "application/json",
            values.as_bytes(),
        );
        body.extend_from_slice(b"--B--\r\n");
        let limits = PartLimits {
            max_operations: 10,
            max_parts: 10,
            max_decoded: LIMITS.max_decoded,
        };
        assert!(matches!(
            read_within(body.clone(), limits, 512 << 10).await,
            Err(IngestError::ExpandsTooMuch { limit }) if limit == 512 << 10
        ));
        read_within(body, limits, 1 << 20).await.unwrap();
    }
}
