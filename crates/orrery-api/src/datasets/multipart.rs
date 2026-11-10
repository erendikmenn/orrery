//! Reading LangSmith's multipart example bodies
//! (`POST`/`PATCH /v1/platform/datasets/{dataset_id}/examples`,
//! `docs/contracts/langsmith-compat.md` section 7.2).
//!
//! Parts, per example: `{id}` (the main part, first), `{id}.inputs`,
//! `{id}.outputs`, `{id}.attachment.{name}` (the name runs to the end, so
//! it may hold periods) and, on updates, `{id}.attachments_operations`.
//! The body is read as a stream: an uncompressed one straight into the
//! parser, a `gzip` or `zstd` one buffered (as sent, at most
//! [`MAX_BODY_BYTES`]) and decoded as a stream, at most
//! [`MAX_DECODED_BYTES`] either way. Attachments go straight to the blob
//! store under the request's [`Upload`]; JSON parts are held, charged to
//! the request's reservation of the read budget as they arrive. A request
//! that is not complete within [`READ_TIMEOUT`] is abandoned.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, header};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt as _};
use http_body_util::BodyExt as _;
use orrery_blob::BlobStore;
use orrery_core::dataset::{
    MAX_ATTACHMENTS_PER_EXAMPLE, MAX_ATTACHMENTS_PER_WRITE, check_attachment_name, parse_time,
};
use orrery_core::ids::{DatasetId, ExampleId, RunId};
use orrery_core::patch::Patch;
use orrery_core::run::Attachment;
use orrery_ingest::IngestError;
use orrery_ingest::body::{BodyLimits, ContentEncoding, decode_stream, read_raw};
use orrery_ingest::budget::Reservation;
use orrery_ingest::parts::{MAX_CONTENT_TYPE_BYTES, Part, Parts};
use orrery_ingest::shape::{JsonText, OPERATION_BYTES, attachment_bytes};
use orrery_meta::{KeptAttachments, MAX_EXAMPLES_PER_WRITE};
use serde_json::{Map, Value};

use crate::datasets::Failure;
use crate::datasets::write::{Draft, DraftCreate, DraftUpdate, Upload, split_names};

/// The most bytes a compressed body may have as sent.
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// The most bytes a body may have decoded, attachments included.
pub const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;
/// The most parts a body may hold.
pub const MAX_PARTS: usize = 200_000;
/// The longest a body may take to arrive.
pub const READ_TIMEOUT: Duration = Duration::from_secs(300);
/// Memory a part takes besides its bytes, while the body is read.
const PART_BYTES: usize = 256;

/// Whether a request creates or updates examples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `POST`: creates.
    Create,
    /// `PATCH`: updates.
    Update,
}

/// The parts of one example.
#[derive(Debug, Default)]
struct ExampleParts {
    main: Map<String, Value>,
    inputs: Option<Value>,
    outputs: Option<Value>,
    attachments: BTreeMap<String, Attachment>,
    operations: Option<Value>,
}

/// What a part's name says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartName<'a> {
    Main(ExampleId),
    Inputs(ExampleId),
    Outputs(ExampleId),
    Attachment(ExampleId, &'a str),
    Operations(ExampleId),
}

impl<'a> PartName<'a> {
    fn parse(name: &'a str) -> Option<Self> {
        let (id, rest) = match name.split_once('.') {
            Some((id, rest)) => (id, Some(rest)),
            None => (name, None),
        };
        let id = ExampleId::from_uuid(uuid::Uuid::try_parse(id).ok()?);
        match rest {
            None => Some(Self::Main(id)),
            Some("inputs") => Some(Self::Inputs(id)),
            Some("outputs") => Some(Self::Outputs(id)),
            Some("attachments_operations") => Some(Self::Operations(id)),
            Some(rest) => rest
                .strip_prefix("attachment.")
                .map(|attachment| Self::Attachment(id, attachment)),
        }
    }
}

type Chunks = Pin<Box<dyn Stream<Item = Result<Bytes, IngestError>> + Send>>;

/// The decoded body as a stream of chunks.
async fn decoded(
    headers: &HeaderMap,
    body: Body,
    reservation: &mut Reservation,
) -> Result<Chunks, Failure> {
    let encoding = headers
        .get(header::CONTENT_ENCODING)
        .map(|value| value.to_str().map_err(|_| IngestError::UnsupportedEncoding))
        .transpose()?;
    let encoding = ContentEncoding::from_header(encoding)?;
    if encoding == ContentEncoding::Identity {
        let limited = http_body_util::Limited::new(body, MAX_DECODED_BYTES);
        let chunks = limited.into_data_stream().map(|chunk| {
            chunk.map_err(|err| {
                if err.is::<http_body_util::LengthLimitError>() {
                    IngestError::DecodedTooLarge {
                        limit: MAX_DECODED_BYTES,
                    }
                } else {
                    IngestError::BodyRead
                }
            })
        });
        return Ok(Box::pin(chunks));
    }
    let limits = BodyLimits {
        max_body_bytes: MAX_BODY_BYTES,
        max_decoded_bytes: MAX_DECODED_BYTES,
        ..BodyLimits::default()
    };
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    let raw = read_raw(body.into_data_stream(), length, limits, reservation).await?;
    Ok(decode_stream(raw, encoding, limits))
}

fn multipart_error(err: multer::Error) -> Failure {
    match err {
        multer::Error::StreamReadFailed(inner) => match inner.downcast::<IngestError>() {
            Ok(err) => (*err).into(),
            Err(_) => IngestError::BodyRead.into(),
        },
        multer::Error::StreamSizeExceeded { .. } | multer::Error::FieldSizeExceeded { .. } => {
            IngestError::DecodedTooLarge {
                limit: MAX_DECODED_BYTES,
            }
            .into()
        }
        _ => Failure::invalid("body", "is not a readable multipart body"),
    }
}

/// Reserves `held` bytes; more than the whole budget is a body that
/// expands too much.
async fn charge(reservation: &mut Reservation, held: usize) -> Result<(), Failure> {
    match reservation.ensure(held).await {
        Ok(()) => Ok(()),
        Err(IngestError::BodyTooLarge { limit }) => {
            Err(IngestError::ExpandsTooMuch { limit }.into())
        }
        Err(err) => Err(err.into()),
    }
}

/// Reads one JSON part, charging it to `reservation` on top of `held`:
/// twice its bytes as they arrive, then, before it is parsed, what is left of
/// its share of the copies of its text that decoding takes
/// ([`orrery_ingest::shape::decoding_bytes`]) and its values.
async fn read_json(
    field: &mut Part<'_>,
    reservation: &mut Reservation,
    held: &mut usize,
    text: &mut JsonText,
    what: &str,
) -> Result<Value, Failure> {
    let mut bytes = BytesMut::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        *held = held.saturating_add(chunk.len().saturating_mul(2));
        charge(reservation, *held).await?;
        bytes.extend_from_slice(&chunk);
        tokio::task::coop::consume_budget().await;
    }
    *held = held.saturating_add(text.add(&bytes));
    charge(reservation, *held).await?;
    orrery_ingest::json::parse(&bytes).map_err(|err| Failure::invalid(what, err.to_string()))
}

/// Streams an attachment part to the blob store.
async fn store_attachment(
    blob: &BlobStore,
    upload: &mut Upload,
    field: &mut Part<'_>,
    (dataset_id, example_id): (DatasetId, ExampleId),
    name: &str,
) -> Result<Attachment, Failure> {
    let content_type = field.attachment_content_type().ok_or_else(|| {
        Failure::invalid(
            "attachment",
            format!(
                "example {example_id}: a content type is at most {MAX_CONTENT_TYPE_BYTES} bytes"
            ),
        )
    })?;
    let part = upload.next_part();
    let mut writer = blob.example_attachment_writer(
        upload.scope(),
        dataset_id,
        example_id,
        upload.id(),
        part,
        u64::try_from(MAX_DECODED_BYTES).unwrap_or(u64::MAX),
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
    let attachment = writer.finish(name, content_type).await?;
    upload.uploaded(attachment.blob_key.clone());
    Ok(attachment)
}

/// Reads the body of a multipart example write (see the module
/// documentation) into drafts, in the order of their main parts.
pub async fn read(
    blob: &BlobStore,
    upload: &mut Upload,
    (dataset_id, kind): (DatasetId, Kind),
    headers: &HeaderMap,
    body: Body,
    reservation: &mut Reservation,
) -> Result<Vec<Draft>, Failure> {
    let read = read_parts(blob, upload, dataset_id, kind, headers, body, reservation);
    // The time covers the attachments' blob writes too, so the body may
    // have arrived in full.
    let parts = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| {
            Failure::new(
                orrery_core::error::ErrorCode::InvalidRequest,
                "the body was not read and its attachments stored within 300 seconds; \
             send fewer attachments per request",
            )
        })??;
    parts
        .into_iter()
        .map(|(id, parts)| draft(kind, id, parts))
        .collect()
}

/// The examples of a body being read, in the order of their main parts.
struct Examples {
    read: Vec<(ExampleId, ExampleParts)>,
    positions: HashMap<ExampleId, usize>,
    /// Bytes the request holds (charged to its reservation).
    held: usize,
    /// The JSON text of the parts read so far.
    text: JsonText,
    /// Attachments stored so far.
    attachments: usize,
}

impl Examples {
    /// Reads a main part.
    async fn main_part(
        &mut self,
        id: ExampleId,
        field: &mut Part<'_>,
        reservation: &mut Reservation,
    ) -> Result<(), Failure> {
        if self.positions.contains_key(&id) {
            return Err(Failure::invalid(
                "body",
                format!("example {id} has two main parts"),
            ));
        }
        if self.read.len() == MAX_EXAMPLES_PER_WRITE {
            return Err(IngestError::TooManyOperations {
                limit: MAX_EXAMPLES_PER_WRITE,
            }
            .into());
        }
        self.held = self.held.saturating_add(OPERATION_BYTES);
        let Value::Object(main) =
            read_json(field, reservation, &mut self.held, &mut self.text, "body").await?
        else {
            return Err(Failure::invalid(
                "body",
                format!("the main part of example {id} is not a JSON object"),
            ));
        };
        self.positions.insert(id, self.read.len());
        self.read.push((
            id,
            ExampleParts {
                main,
                ..ExampleParts::default()
            },
        ));
        Ok(())
    }

    /// Reads a part other than a main part, after its main part.
    async fn other_part(
        &mut self,
        (blob, upload, dataset_id): (&BlobStore, &mut Upload, DatasetId),
        part: PartName<'_>,
        field: &mut Part<'_>,
        reservation: &mut Reservation,
    ) -> Result<(), Failure> {
        let id = match part {
            PartName::Main(id)
            | PartName::Inputs(id)
            | PartName::Outputs(id)
            | PartName::Attachment(id, _)
            | PartName::Operations(id) => id,
        };
        let Some((_, parts)) = self
            .positions
            .get(&id)
            .and_then(|&position| self.read.get_mut(position))
        else {
            return Err(Failure::invalid(
                "body",
                format!("a part of example {id} comes before its main part"),
            ));
        };
        let twice = || Failure::invalid("body", format!("example {id} has a part twice"));
        match part {
            PartName::Main(_) => {}
            PartName::Inputs(_) | PartName::Outputs(_) | PartName::Operations(_) => {
                let (slot, what) = match part {
                    PartName::Inputs(_) => (&mut parts.inputs, "inputs"),
                    PartName::Outputs(_) => (&mut parts.outputs, "outputs"),
                    _ => (&mut parts.operations, "attachments_operations"),
                };
                if slot.is_some() {
                    return Err(twice());
                }
                *slot = Some(
                    read_json(field, reservation, &mut self.held, &mut self.text, what).await?,
                );
            }
            PartName::Attachment(_, attachment) => {
                check_attachment_name("attachment", attachment)?;
                if parts.attachments.contains_key(attachment) {
                    return Err(twice());
                }
                if parts.attachments.len() == MAX_ATTACHMENTS_PER_EXAMPLE {
                    return Err(Failure::invalid(
                        "attachment",
                        format!(
                            "example {id}: an example has at most \
                             {MAX_ATTACHMENTS_PER_EXAMPLE} attachments"
                        ),
                    ));
                }
                if self.attachments == MAX_ATTACHMENTS_PER_WRITE {
                    return Err(Failure::new(
                        orrery_core::error::ErrorCode::PayloadTooLarge,
                        format!(
                            "a write uploads at most {MAX_ATTACHMENTS_PER_WRITE} attachments; \
                             send them in several requests"
                        ),
                    ));
                }
                self.attachments += 1;
                self.held = self.held.saturating_add(attachment_bytes(
                    attachment.len(),
                    field.attachment_content_type().map_or(0, |text| text.len()),
                ));
                charge(reservation, self.held).await?;
                let stored =
                    store_attachment(blob, upload, field, (dataset_id, id), attachment).await?;
                parts.attachments.insert(attachment.to_owned(), stored);
            }
        }
        Ok(())
    }
}

async fn read_parts(
    blob: &BlobStore,
    upload: &mut Upload,
    dataset_id: DatasetId,
    kind: Kind,
    headers: &HeaderMap,
    body: Body,
    reservation: &mut Reservation,
) -> Result<Vec<(ExampleId, ExampleParts)>, Failure> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let boundary = multer::parse_boundary(content_type)
        .map_err(|_| Failure::invalid("body", "must be multipart/form-data with a boundary"))?;
    let chunks = decoded(headers, body, reservation).await?;
    let mut multipart = Parts::new(chunks, boundary);
    let mut examples = Examples {
        read: Vec::new(),
        positions: HashMap::new(),
        held: reservation.reserved(),
        text: JsonText::new(MAX_DECODED_BYTES),
        attachments: 0,
    };
    let mut count = 0_usize;
    while let Some(mut field) = multipart.next_part().await.map_err(multipart_error)? {
        count += 1;
        if count > MAX_PARTS {
            return Err(IngestError::TooManyParts { limit: MAX_PARTS }.into());
        }
        examples.held = examples.held.saturating_add(PART_BYTES);
        charge(reservation, examples.held).await?;
        let name = field.name().map(str::to_owned).unwrap_or_default();
        let Some(part) = PartName::parse(&name) else {
            return Err(Failure::invalid(
                "body",
                "a part's name is not {id}, {id}.inputs, {id}.outputs, \
                 {id}.attachment.{name} or {id}.attachments_operations",
            ));
        };
        match part {
            PartName::Main(id) => examples.main_part(id, &mut field, reservation).await?,
            part => {
                examples
                    .other_part(
                        (blob, &mut *upload, dataset_id),
                        part,
                        &mut field,
                        reservation,
                    )
                    .await?;
            }
        }
    }
    let examples = examples.read;
    if examples.is_empty() {
        return Err(Failure::invalid("body", "names no example"));
    }
    if kind == Kind::Create
        && let Some((id, _)) = examples
            .iter()
            .find(|(_, parts)| parts.operations.is_some())
    {
        return Err(Failure::invalid(
            "attachments_operations",
            format!("example {id}: only updates have attachments_operations"),
        ));
    }
    Ok(examples)
}

/// A JSON value of a main part's field that must be an object (or
/// absent).
fn object_field(
    main: &Map<String, Value>,
    field: &str,
) -> Result<Option<Map<String, Value>>, Failure> {
    match main.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map.clone())),
        Some(_) => Err(Failure::invalid(field, "must be a JSON object")),
    }
}

/// An object part's value (`inputs`, or `outputs` that may be `null`).
fn object_part(
    value: Option<Value>,
    field: &str,
    nullable: bool,
) -> Result<Option<Value>, Failure> {
    match value {
        Some(Value::Object(map)) => Ok(Some(Value::Object(map))),
        Some(Value::Null) if nullable => Ok(Some(Value::Null)),
        None => Ok(None),
        Some(_) => Err(Failure::invalid(field, "must be a JSON object")),
    }
}

/// `attachments_operations`: `{rename: {old: new}, retain: [names]}`.
pub fn kept_attachments(value: Value) -> Result<KeptAttachments, Failure> {
    let field = "attachments_operations";
    let Value::Object(operations) = value else {
        return Err(Failure::invalid(field, "must be a JSON object"));
    };
    let mut kept = KeptAttachments::default();
    match operations.get("retain") {
        None | Some(Value::Null) => {}
        Some(Value::Array(names)) => {
            for name in names {
                let Value::String(name) = name else {
                    return Err(Failure::invalid(field, "retain must list names"));
                };
                check_attachment_name("attachments_operations.retain", name)?;
                kept.retain.push(name.clone());
            }
        }
        Some(_) => return Err(Failure::invalid(field, "retain must list names")),
    }
    match operations.get("rename") {
        None | Some(Value::Null) => {}
        Some(Value::Object(pairs)) => {
            for (old, new) in pairs {
                let Value::String(new) = new else {
                    return Err(Failure::invalid(field, "rename must map names to names"));
                };
                check_attachment_name("attachments_operations.rename", old)?;
                check_attachment_name("attachments_operations.rename", new)?;
                kept.rename.push((old.clone(), new.clone()));
            }
        }
        Some(_) => return Err(Failure::invalid(field, "rename must map names to names")),
    }
    Ok(kept)
}

/// A main part's `created_at`.
fn created_at(main: &Map<String, Value>) -> Result<Option<orrery_core::time::Timestamp>, Failure> {
    match main.get("created_at") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => parse_time(text)
            .map(Some)
            .ok_or_else(|| Failure::invalid("created_at", "must be an RFC 3339 timestamp")),
        Some(_) => Err(Failure::invalid(
            "created_at",
            "must be an RFC 3339 timestamp",
        )),
    }
}

/// A create's main-part fields: `source_run_id`, `use_source_run_io`,
/// `use_source_run_attachments`.
fn source_fields(main: &Map<String, Value>, create: &mut DraftCreate) -> Result<(), Failure> {
    create.source_run_id = match main.get("source_run_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(
            text.parse::<RunId>()
                .map_err(|_| Failure::invalid("source_run_id", "must be a UUID"))?,
        ),
        Some(_) => return Err(Failure::invalid("source_run_id", "must be a UUID")),
    };
    create.use_source_run_io = match main.get("use_source_run_io") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(Failure::invalid("use_source_run_io", "must be a boolean")),
    };
    create.source_attachments = match main.get("use_source_run_attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| match name {
                Value::String(name) => Ok(name.clone()),
                _ => Err(Failure::invalid(
                    "use_source_run_attachments",
                    "must list attachment names",
                )),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(Failure::invalid(
                "use_source_run_attachments",
                "must list attachment names",
            ));
        }
    };
    Ok(())
}

/// The draft of one example's parts.
fn draft(kind: Kind, id: ExampleId, parts: ExampleParts) -> Result<Draft, Failure> {
    let main = parts.main;
    let split = split_names("split", main.get("split"))?;
    let metadata = object_field(&main, "metadata")?;
    let inputs = object_part(parts.inputs, "inputs", false)?;
    let outputs = object_part(parts.outputs, "outputs", true)?;
    Ok(match kind {
        Kind::Create => {
            let mut create = DraftCreate::new(id);
            create.created_at = created_at(&main)?;
            create.inputs = inputs;
            create.outputs = outputs.filter(|value| !value.is_null());
            create.metadata = metadata.unwrap_or_default();
            create.split = split;
            create.attachments = parts.attachments;
            source_fields(&main, &mut create)?;
            Draft::Create(create)
        }
        Kind::Update => {
            let mut update = DraftUpdate::new(id);
            update.inputs = inputs;
            update.outputs = match outputs {
                None => Patch::Unchanged,
                Some(Value::Null) => Patch::Clear,
                Some(value) => Patch::Set(value),
            };
            update.metadata = metadata;
            update.split = split;
            update.attachments = parts.attachments;
            update.kept = parts.operations.map(kept_attachments).transpose()?;
            Draft::Update(update)
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";

    #[test]
    fn part_names_follow_the_sdks() {
        let id: ExampleId = ID.parse().unwrap();
        assert_eq!(PartName::parse(ID), Some(PartName::Main(id)));
        assert_eq!(
            PartName::parse(&format!("{ID}.inputs")),
            Some(PartName::Inputs(id))
        );
        assert_eq!(
            PartName::parse(&format!("{ID}.outputs")),
            Some(PartName::Outputs(id))
        );
        assert_eq!(
            PartName::parse(&format!("{ID}.attachment.report.v2.pdf")),
            Some(PartName::Attachment(id, "report.v2.pdf"))
        );
        assert_eq!(
            PartName::parse(&format!("{ID}.attachments_operations")),
            Some(PartName::Operations(id))
        );
        for bad in [
            "not-a-uuid",
            &format!("{ID}.other"),
            &format!("{ID}.attachment"),
            &format!("post.{ID}"),
            "",
        ] {
            assert_eq!(PartName::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn main_parts_become_drafts() {
        let id: ExampleId = ID.parse().unwrap();
        let run = RunId::new_v7();
        let parts = ExampleParts {
            main: json!({
                "created_at": "2026-10-28 10:00:00.5+00:00", "metadata": {"k": 1},
                "split": ["a", "b"], "source_run_id": run.to_string(),
                "use_source_run_io": true, "use_source_run_attachments": ["x"],
                "dataset_id": "ignored",
            })
            .as_object()
            .unwrap()
            .clone(),
            inputs: Some(json!({"q": 1})),
            outputs: Some(Value::Null),
            ..ExampleParts::default()
        };
        let Draft::Create(create) = draft(Kind::Create, id, parts).unwrap() else {
            panic!("a create");
        };
        assert_eq!(
            create.created_at,
            Some(orrery_core::time::Timestamp::parse("2026-10-28T10:00:00.5Z").unwrap())
        );
        assert_eq!(create.split, Some(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!(create.source_run_id, Some(run));
        assert!(create.use_source_run_io);
        assert_eq!(create.source_attachments, ["x"]);
        assert_eq!(create.outputs, None);

        let parts = ExampleParts {
            outputs: Some(Value::Null),
            operations: Some(json!({"retain": ["a"], "rename": {"b": "c"}})),
            ..ExampleParts::default()
        };
        let Draft::Update(update) = draft(Kind::Update, id, parts).unwrap() else {
            panic!("an update");
        };
        assert_eq!(update.outputs, Patch::Clear);
        assert_eq!(
            update.kept,
            Some(KeptAttachments {
                retain: vec!["a".to_owned()],
                rename: vec![("b".to_owned(), "c".to_owned())],
            })
        );
        assert_eq!(update.metadata, None);
    }

    #[test]
    fn invalid_main_parts_name_the_field() {
        let id: ExampleId = ID.parse().unwrap();
        for (main, field) in [
            (json!({"created_at": "yesterday"}), "created_at"),
            (json!({"metadata": [1]}), "metadata"),
            (json!({"split": 3}), "split"),
            (json!({"source_run_id": "x"}), "source_run_id"),
            (json!({"use_source_run_io": "yes"}), "use_source_run_io"),
            (
                json!({"use_source_run_attachments": [1]}),
                "use_source_run_attachments",
            ),
        ] {
            let parts = ExampleParts {
                main: main.as_object().unwrap().clone(),
                ..ExampleParts::default()
            };
            let err = draft(Kind::Create, id, parts).unwrap_err();
            assert_eq!(err.field.as_deref(), Some(field), "{main}");
        }
        let parts = ExampleParts {
            inputs: Some(json!([1])),
            ..ExampleParts::default()
        };
        assert!(draft(Kind::Create, id, parts).is_err());
        for operations in [
            json!([]),
            json!({"retain": "a"}),
            json!({"rename": {"a": 1}}),
        ] {
            assert!(
                kept_attachments(operations.clone()).is_err(),
                "{operations}"
            );
        }
    }

    #[test]
    fn inputs_may_not_be_null_but_outputs_may() {
        let id: ExampleId = ID.parse().unwrap();
        for kind in [Kind::Create, Kind::Update] {
            let parts = ExampleParts {
                inputs: Some(Value::Null),
                ..ExampleParts::default()
            };
            let err = draft(kind, id, parts).unwrap_err();
            assert_eq!(err.field.as_deref(), Some("inputs"), "{kind:?}");
            let parts = ExampleParts {
                outputs: Some(json!([1])),
                ..ExampleParts::default()
            };
            let err = draft(kind, id, parts).unwrap_err();
            assert_eq!(err.field.as_deref(), Some("outputs"), "{kind:?}");
        }
        assert_eq!(
            object_part(Some(Value::Null), "outputs", true).unwrap(),
            Some(Value::Null)
        );
    }

    #[test]
    fn the_size_limits_are_those_of_the_contract() {
        assert_eq!(MAX_BODY_BYTES, 64 << 20);
        assert_eq!(MAX_DECODED_BYTES, 256 << 20);
        // `decoded` names them on top of the defaults: the same values, so
        // a later change of one side has to look at the other.
        assert_eq!(BodyLimits::default().max_body_bytes, MAX_BODY_BYTES);
        assert_eq!(BodyLimits::default().max_decoded_bytes, MAX_DECODED_BYTES);
    }

    #[test]
    fn the_parsers_size_errors_are_a_payload_too_large() {
        for err in [
            multer::Error::StreamSizeExceeded { limit: 1 },
            multer::Error::FieldSizeExceeded {
                limit: 1,
                field_name: None,
            },
        ] {
            assert_eq!(
                multipart_error(err),
                Failure::from(IngestError::DecodedTooLarge {
                    limit: MAX_DECODED_BYTES
                })
            );
        }
        let other = multipart_error(multer::Error::IncompleteStream);
        assert_eq!(other.field.as_deref(), Some("body"));
    }

    #[tokio::test]
    async fn a_charge_reserves_and_more_than_the_budget_expands_too_much() {
        let budget = orrery_ingest::budget::MemoryBudget::new(2_048, Duration::from_millis(1));
        let mut reservation = budget.reservation();
        charge(&mut reservation, 1_500).await.unwrap();
        assert!(reservation.reserved() >= 1_500);
        let failure = charge(&mut reservation, 2_049).await.unwrap_err();
        assert_eq!(
            failure,
            Failure::from(IngestError::ExpandsTooMuch { limit: 2_048 })
        );
        // Another request's reservation leaves no room: busy, not too large.
        let mut other = budget.reservation();
        let failure = charge(&mut other, 1_500).await.unwrap_err();
        assert_eq!(failure, Failure::busy());
    }
}
