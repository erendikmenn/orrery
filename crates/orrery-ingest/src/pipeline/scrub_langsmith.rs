//! The archive scrub of LangSmith records (`docs/contracts/data-model.md`
//! section 4.4, ADR 0034): the operations of tombstoned traces leave the
//! archive. A single-operation record wholly covered is removed. A batch
//! keeps every operation's position (`scrubbed_ops`) with a stub in its
//! place; a multipart body keeps every part with empty bytes, because
//! attachment keys use the part index and operation indexes follow main
//! parts. Feedback records of a tombstoned run are removed.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use bytes::Bytes;
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_core::ids::{FeedbackId, RunId, TraceId};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use super::decode::{Candidate, candidate};
use super::scrub::{ScrubError, Scrubbed};
use crate::json;
use crate::langsmith::batch::parse_batch;
use crate::langsmith::identity::Draft;
use crate::langsmith::multipart::PartName;
use crate::langsmith::op::OpKind;

/// What the tombstones of a workspace name.
#[derive(Clone, Debug, Default)]
pub struct Tombstoned {
    /// The deleted traces.
    pub traces: HashSet<TraceId>,
    /// The runs of the deleted traces, as far as they were stored.
    pub runs: HashSet<RunId>,
    /// The feedback on them, as far as it was stored.
    pub feedback: HashSet<FeedbackId>,
}

impl Tombstoned {
    /// Whether nothing is tombstoned.
    pub fn is_empty(&self) -> bool {
        self.traces.is_empty() && self.runs.is_empty() && self.feedback.is_empty()
    }
}

/// Whether an operation that decoded to `candidate` belongs to a tombstoned
/// trace.
fn covered(candidate: &Candidate, tombstoned: &Tombstoned) -> bool {
    if tombstoned.runs.contains(&candidate.head.id) {
        return true;
    }
    let trace = match &candidate.draft {
        Draft::Placed(placement) => Some(placement.trace_id),
        Draft::UnderParent { trace_hint, .. } => *trace_hint,
        Draft::Stored { .. } => None,
    };
    trace.is_some_and(|trace| tombstoned.traces.contains(&trace))
}

/// The body of a record whose operations are all covered is removed, and a
/// partly covered one rewritten by `rewrite`. `feedback` says how its
/// feedback parts fared: some covered, or some kept (a body with covered
/// feedback is rewritten even when no operation is covered, and is removed
/// only when nothing else of it is kept).
fn finish(
    mut envelope: ArchiveEnvelope,
    positions: BTreeSet<u32>,
    total: usize,
    feedback: FeedbackParts,
    rewritten: impl FnOnce() -> Result<Vec<u8>, ScrubError>,
) -> Result<Scrubbed, ScrubError> {
    if positions.is_empty() && !feedback.covered {
        return Ok(Scrubbed::Unchanged);
    }
    if positions.len() == total && !feedback.kept {
        return Ok(Scrubbed::Removed);
    }
    let body = rewritten()?;
    envelope.content_encoding = None;
    envelope.scrubbed = true;
    envelope.scrubbed_ops = positions.into_iter().collect();
    Ok(Scrubbed::Replaced(Box::new(ArchiveRecord {
        envelope,
        body: Bytes::from(body),
    })))
}

fn scrub_single(
    envelope: &ArchiveEnvelope,
    body: &[u8],
    tombstoned: &Tombstoned,
) -> Result<Scrubbed, ScrubError> {
    let Ok(Value::Object(object)) = json::parse(body) else {
        return Err(ScrubError::Invalid);
    };
    let kind = if envelope.protocol == ArchiveProtocol::LangsmithRun {
        OpKind::Post
    } else {
        OpKind::Patch
    };
    let path_run = (kind == OpKind::Patch)
        .then(|| {
            envelope
                .path
                .rsplit('/')
                .next()
                .and_then(|id| id.parse().ok())
        })
        .flatten();
    if path_run.is_some_and(|run: RunId| tombstoned.runs.contains(&run)) {
        return Ok(Scrubbed::Removed);
    }
    let candidate =
        candidate(0, kind, object, path_run, true, Vec::new()).map_err(|_| ScrubError::Invalid)?;
    Ok(if covered(&candidate, tombstoned) {
        Scrubbed::Removed
    } else {
        Scrubbed::Unchanged
    })
}

#[derive(Deserialize)]
struct RawBatch<'a> {
    #[serde(borrow, default)]
    post: Option<&'a RawValue>,
    #[serde(borrow, default)]
    patch: Option<&'a RawValue>,
}

fn raw_ops(list: Option<&RawValue>) -> Result<Vec<&RawValue>, ScrubError> {
    let Some(list) = list else {
        return Ok(Vec::new());
    };
    if list.get() == "null" {
        return Ok(Vec::new());
    }
    serde_json::from_str(list.get()).map_err(|_| ScrubError::Invalid)
}

fn scrub_batch(
    envelope: ArchiveEnvelope,
    body: &[u8],
    tombstoned: &Tombstoned,
) -> Result<Scrubbed, ScrubError> {
    let ops = parse_batch(body).map_err(|_| ScrubError::Invalid)?;
    let total = ops.len();
    let mut positions = BTreeSet::new();
    for (index, (kind, object)) in (0_u32..).zip(ops) {
        let Ok(object) = object else { continue };
        if let Ok(candidate) = candidate(index, kind, object, None, false, Vec::new())
            && covered(&candidate, tombstoned)
        {
            positions.insert(index);
        }
    }
    let rewrite = || {
        let text = json::repair(body);
        let located = json::rename_raw_value_keys(&text);
        let batch: RawBatch<'_> =
            serde_json::from_str(&located).map_err(|_| ScrubError::Invalid)?;
        let mut splices: Vec<(usize, usize, String)> = Vec::new();
        let raws = raw_ops(batch.post)?
            .into_iter()
            .chain(raw_ops(batch.patch)?);
        for (index, raw) in (0_u32..).zip(raws) {
            if positions.contains(&index) {
                let id: IdOnly<'_> =
                    serde_json::from_str(raw.get()).map_err(|_| ScrubError::Invalid)?;
                let start = (raw.get().as_ptr() as usize)
                    .checked_sub(located.as_ptr() as usize)
                    .ok_or(ScrubError::Invalid)?;
                splices.push((
                    start,
                    start + raw.get().len(),
                    format!(
                        "{{\"id\":{}}}",
                        serde_json::to_string(id.id.as_ref()).map_err(|_| ScrubError::Invalid)?
                    ),
                ));
            }
        }
        splices.sort();
        let mut out = String::with_capacity(text.len());
        let mut at = 0_usize;
        for (start, end, stub) in splices {
            out.push_str(text.get(at..start).ok_or(ScrubError::Invalid)?);
            out.push_str(&stub);
            at = end;
        }
        out.push_str(text.get(at..).ok_or(ScrubError::Invalid)?);
        verify_batch(body, out.as_bytes(), &positions)?;
        Ok(out.into_bytes())
    };
    finish(
        envelope,
        positions.clone(),
        total,
        FeedbackParts::default(),
        rewrite,
    )
}

#[derive(Deserialize)]
struct IdOnly<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
}

fn verify_batch(
    original: &[u8],
    scrubbed: &[u8],
    positions: &BTreeSet<u32>,
) -> Result<(), ScrubError> {
    let before = parse_batch(original).map_err(|_| ScrubError::Invalid)?;
    let after = parse_batch(scrubbed).map_err(|_| ScrubError::Mismatch)?;
    if before.len() != after.len() {
        return Err(ScrubError::Mismatch);
    }
    for (index, ((old_kind, old), (new_kind, new))) in (0_u32..).zip(before.iter().zip(&after)) {
        if old_kind != new_kind {
            return Err(ScrubError::Mismatch);
        }
        if positions.contains(&index) {
            let stub = new.as_ref().map_err(|_| ScrubError::Mismatch)?;
            if stub.len() != 1 || !stub.contains_key("id") {
                return Err(ScrubError::Mismatch);
            }
        } else if old != new {
            return Err(ScrubError::Mismatch);
        }
    }
    Ok(())
}

/// How the feedback parts of a multipart body fared in a scrub.
#[derive(Clone, Copy, Default)]
struct FeedbackParts {
    /// Some is about a deleted trace.
    covered: bool,
    /// Some is not.
    kept: bool,
}

/// One part of a multipart body, by byte range of the body.
struct RawPart<'a> {
    headers: &'a [u8],
    content: &'a [u8],
}

/// The parts of a multipart body, and the bytes before the first and after
/// the last boundary.
fn split_parts<'a>(body: &'a [u8], boundary: &str) -> Result<Vec<RawPart<'a>>, ScrubError> {
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let mut at = body
        .windows(delimiter.len())
        .position(|w| w == delimiter)
        .ok_or(ScrubError::Invalid)?;
    let mut parts = Vec::new();
    loop {
        at += delimiter.len();
        let rest = body.get(at..).ok_or(ScrubError::Invalid)?;
        if rest.starts_with(b"--") {
            return Ok(parts);
        }
        // Past the delimiter's line ending.
        at += rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or(ScrubError::Invalid)?
            + 2;
        let rest = body.get(at..).ok_or(ScrubError::Invalid)?;
        let header_end = rest
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or(ScrubError::Invalid)?;
        let headers = rest.get(..header_end).ok_or(ScrubError::Invalid)?;
        let content_start = at + header_end + 4;
        let next = format!("\r\n--{boundary}");
        let rest = body.get(content_start..).ok_or(ScrubError::Invalid)?;
        let content_len = rest
            .windows(next.len())
            .position(|w| w == next.as_bytes())
            .ok_or(ScrubError::Invalid)?;
        let content = rest.get(..content_len).ok_or(ScrubError::Invalid)?;
        parts.push(RawPart { headers, content });
        at = content_start + content_len + 2;
    }
}

/// The name of a part (`Content-Disposition: form-data; name="..."`).
fn part_name(headers: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(headers).ok()?;
    let line = text
        .split("\r\n")
        .find(|line| line.to_ascii_lowercase().starts_with("content-disposition"))?;
    let (_, rest) = line.split_once("name=\"")?;
    rest.split('"').next()
}

/// A part's headers with its `Content-Length` set to `length`.
fn with_length(headers: &[u8], length: usize) -> Result<Vec<u8>, ScrubError> {
    let text = std::str::from_utf8(headers).map_err(|_| ScrubError::Invalid)?;
    let mut lines = Vec::new();
    for line in text.split("\r\n") {
        if line.to_ascii_lowercase().starts_with("content-length") {
            lines.push(format!("Content-Length: {length}"));
        } else {
            lines.push(line.to_owned());
        }
    }
    Ok(lines.join("\r\n").into_bytes())
}

fn scrub_multipart(
    envelope: ArchiveEnvelope,
    body: &[u8],
    tombstoned: &Tombstoned,
) -> Result<Scrubbed, ScrubError> {
    let boundary = envelope
        .content_type
        .as_deref()
        .and_then(|content_type| multer::parse_boundary(content_type).ok())
        .ok_or(ScrubError::Invalid)?;
    let parts = split_parts(body, &boundary)?;
    let mut covered_runs: HashSet<RunId> = HashSet::new();
    let mut positions = BTreeSet::new();
    let mut total = 0_u32;
    let mut feedback = FeedbackParts::default();
    for part in &parts {
        let name = part_name(part.headers).unwrap_or_default();
        if matches!(PartName::parse(name), Some(PartName::Feedback(_))) {
            if part_covered(name, part.content, &HashSet::new(), tombstoned) {
                feedback.covered = true;
            } else {
                feedback.kept = true;
            }
        }
        if let Some(PartName::Main(kind, run)) = PartName::parse(name) {
            let index = total;
            total = total.saturating_add(1);
            let Ok(Value::Object(object)) = json::parse(part.content) else {
                continue;
            };
            if let Ok(candidate) = candidate(index, kind, object, Some(run), false, Vec::new())
                && covered(&candidate, tombstoned)
            {
                covered_runs.insert(run);
                positions.insert(index);
            }
        }
    }
    let total_usize = usize::try_from(total).unwrap_or(usize::MAX);
    let rewrite = || {
        let delimiter = format!("--{boundary}");
        let mut out = Vec::with_capacity(body.len());
        for part in &parts {
            let name = part_name(part.headers).unwrap_or_default();
            let drop_content = part_covered(name, part.content, &covered_runs, tombstoned);
            out.extend_from_slice(delimiter.as_bytes());
            out.extend_from_slice(b"\r\n");
            if drop_content {
                let replacement = feedback_stub(name, part.content);
                out.extend_from_slice(&with_length(part.headers, replacement.len())?);
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(replacement.as_bytes());
            } else {
                out.extend_from_slice(part.headers);
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(part.content);
            }
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(delimiter.as_bytes());
        out.extend_from_slice(b"--\r\n");
        verify_multipart(&parts, &out, &boundary, &covered_runs, tombstoned)?;
        Ok(out)
    };
    finish(envelope, positions, total_usize, feedback, rewrite)
}

/// What a covered part is replaced with: nothing, or for a feedback part
/// the identifiers of its write and a placeholder key, so that it still
/// decodes as a feedback entry (a replay counts it among the record's
/// `seq` values) and is fenced again by what it names.
fn feedback_stub(name: &str, content: &[u8]) -> String {
    if !matches!(PartName::parse(name), Some(PartName::Feedback(_))) {
        return String::new();
    }
    let Ok(Value::Object(object)) = json::parse(content) else {
        return "{\"key\":\"deleted\"}".to_owned();
    };
    let mut stub = serde_json::Map::new();
    for field in ["run_id", "trace_id"] {
        if let Some(value) = object.get(field) {
            stub.insert(field.to_owned(), value.clone());
        }
    }
    stub.insert("key".to_owned(), Value::String("deleted".to_owned()));
    Value::Object(stub).to_string()
}

/// Whether a part's content goes: any part of a covered operation, and a
/// feedback part about a covered run or trace, or naming deleted feedback.
fn part_covered(
    name: &str,
    content: &[u8],
    covered_runs: &HashSet<RunId>,
    tombstoned: &Tombstoned,
) -> bool {
    match PartName::parse(name) {
        Some(
            PartName::Main(_, run) | PartName::Field(_, run, _) | PartName::Attachment(run, _),
        ) => covered_runs.contains(&run),
        Some(PartName::Feedback(id)) => {
            tombstoned.feedback.contains(&id) || feedback_covered(content, covered_runs, tombstoned)
        }
        None => false,
    }
}

/// Whether the feedback JSON in `content` is about a covered run or trace.
fn feedback_covered(
    content: &[u8],
    covered_runs: &HashSet<RunId>,
    tombstoned: &Tombstoned,
) -> bool {
    let Ok(Value::Object(object)) = json::parse(content) else {
        return false;
    };
    let run = object
        .get("run_id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse::<RunId>().ok());
    let trace = object
        .get("trace_id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse::<TraceId>().ok());
    run.is_some_and(|run| covered_runs.contains(&run) || tombstoned.runs.contains(&run))
        || trace.is_some_and(|trace| tombstoned.traces.contains(&trace))
}

/// The gate of a multipart rewrite: the same parts in the same order, the
/// uncovered ones byte for byte, the covered ones empty.
fn verify_multipart(
    before: &[RawPart<'_>],
    scrubbed: &[u8],
    boundary: &str,
    covered_runs: &HashSet<RunId>,
    tombstoned: &Tombstoned,
) -> Result<(), ScrubError> {
    let after = split_parts(scrubbed, boundary).map_err(|_| ScrubError::Mismatch)?;
    if after.len() != before.len() {
        return Err(ScrubError::Mismatch);
    }
    for (old, new) in before.iter().zip(&after) {
        let name = part_name(old.headers).unwrap_or_default();
        if part_name(new.headers).unwrap_or_default() != name {
            return Err(ScrubError::Mismatch);
        }
        if part_covered(name, old.content, covered_runs, tombstoned) {
            if new.content != feedback_stub(name, old.content).as_bytes() {
                return Err(ScrubError::Mismatch);
            }
        } else if old.content != new.content || old.headers != new.headers {
            return Err(ScrubError::Mismatch);
        }
    }
    Ok(())
}

/// The row of an `orrery-feedback` record and of a LangSmith feedback
/// create.
fn feedback_record_covered(body: &[u8], tombstoned: &Tombstoned) -> bool {
    let Ok(Value::Object(object)) = json::parse(body) else {
        return false;
    };
    let row = object
        .get("feedback")
        .and_then(Value::as_object)
        .unwrap_or(&object);
    if row
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| id.parse::<FeedbackId>().ok())
        .is_some_and(|id| tombstoned.feedback.contains(&id))
    {
        return true;
    }
    let empty = HashSet::new();
    let text = serde_json::to_vec(row).unwrap_or_default();
    feedback_covered(&text, &empty, tombstoned)
}

/// Scrubs a LangSmith record's decoded body.
pub(super) fn scrub_decoded(
    envelope: ArchiveEnvelope,
    body: &[u8],
    tombstoned: &Tombstoned,
) -> Result<Scrubbed, ScrubError> {
    match envelope.protocol {
        ArchiveProtocol::LangsmithRun | ArchiveProtocol::LangsmithPatch => {
            scrub_single(&envelope, body, tombstoned)
        }
        ArchiveProtocol::LangsmithBatch => scrub_batch(envelope, body, tombstoned),
        ArchiveProtocol::LangsmithMultipart => scrub_multipart(envelope, body, tombstoned),
        ArchiveProtocol::OrreryFeedback | ArchiveProtocol::LangsmithFeedback => {
            if feedback_record_covered(body, tombstoned) {
                Ok(Scrubbed::Removed)
            } else {
                Ok(Scrubbed::Unchanged)
            }
        }
        // An update or delete names only its feedback, in the path.
        ArchiveProtocol::LangsmithFeedbackUpdate | ArchiveProtocol::LangsmithFeedbackDelete => {
            let named = envelope
                .path
                .rsplit('/')
                .next()
                .and_then(|id| id.parse::<FeedbackId>().ok())
                .is_some_and(|id| tombstoned.feedback.contains(&id));
            Ok(if named {
                Scrubbed::Removed
            } else {
                Scrubbed::Unchanged
            })
        }
        _ => Ok(Scrubbed::Unchanged),
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{RequestId, WorkspaceId};
    use orrery_core::time::Timestamp;
    use serde_json::json;

    use super::*;
    use crate::testing::Multipart;

    fn envelope(protocol: ArchiveProtocol, content_type: Option<String>) -> ArchiveEnvelope {
        ArchiveEnvelope {
            request_id: RequestId::new_v7(),
            received_at: Timestamp::now(),
            workspace_id: WorkspaceId::new_v7(),
            protocol,
            path: "/langsmith/runs".to_owned(),
            content_type,
            content_encoding: None,
            project_hint: None,
            seq_base: 1,
            seq_count: 2,
            mapping_rules: 4,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redacted_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
            scrubbed: false,
        }
    }

    fn post(id: RunId) -> Value {
        let start = Timestamp::parse("2026-11-01T00:00:00Z").unwrap();
        json!({"id": id.to_string(), "trace_id": id.to_string(), "name": "n", "run_type": "chain",
               "start_time": start.to_rfc3339(), "dotted_order": crate::testing::dotted_order(None, start, id),
               "inputs": {"secret": "bye"}, "session_name": "p"})
    }

    fn tombstoned(run: RunId) -> Tombstoned {
        Tombstoned {
            traces: [TraceId::from_uuid(run.as_uuid())].into(),
            runs: HashSet::new(),
            feedback: HashSet::new(),
        }
    }

    #[test]
    fn a_batch_keeps_positions_and_loses_the_covered_ops() {
        let (doomed, kept) = (RunId::new_v7(), RunId::new_v7());
        let body = serde_json::to_vec(&json!({"post": [post(doomed), post(kept)]})).unwrap();
        let scrubbed = scrub_batch(
            envelope(ArchiveProtocol::LangsmithBatch, None),
            &body,
            &tombstoned(doomed),
        )
        .unwrap();
        let Scrubbed::Replaced(record) = scrubbed else {
            panic!("{scrubbed:?}")
        };
        assert_eq!(record.envelope.scrubbed_ops, vec![0]);
        assert!(record.envelope.scrubbed);
        let text = std::str::from_utf8(&record.body).unwrap();
        assert!(
            !text.contains("bye\",\"a") || text.matches("bye").count() == 1,
            "{text}"
        );
        assert_eq!(
            text.matches("bye").count(),
            1,
            "the kept op keeps its input: {text}"
        );
        assert!(text.contains(&format!("{{\"id\":\"{doomed}\"}}")), "{text}");
    }

    #[test]
    fn a_batch_holding_the_raw_value_marker_as_a_key_is_still_scrubbed() {
        let (kept, gone) = (RunId::new_v7(), RunId::new_v7());
        let marked = |id| {
            let mut run = post(id);
            run["inputs"] = json!({"$serde_json::private::RawValue": "customer text"});
            run
        };
        let body = serde_json::to_vec(&json!({"post": [marked(kept), marked(gone)]})).unwrap();
        let envelope = envelope(ArchiveProtocol::LangsmithBatch, None);
        let Scrubbed::Replaced(record) = scrub_batch(envelope, &body, &tombstoned(gone)).unwrap()
        else {
            panic!("one of two operations is covered");
        };
        assert_eq!(record.envelope.scrubbed_ops, [1]);
        let expected = json!({"post": [marked(kept), {"id": gone.to_string()}]});
        assert_eq!(record.body, serde_json::to_vec(&expected).unwrap());
    }

    #[test]
    fn a_wholly_covered_batch_is_removed_and_a_single_create_goes() {
        let doomed = RunId::new_v7();
        let body = serde_json::to_vec(&json!({"post": [post(doomed)]})).unwrap();
        assert_eq!(
            scrub_batch(
                envelope(ArchiveProtocol::LangsmithBatch, None),
                &body,
                &tombstoned(doomed)
            )
            .unwrap(),
            Scrubbed::Removed
        );
        let single = serde_json::to_vec(&post(doomed)).unwrap();
        assert_eq!(
            scrub_single(
                &envelope(ArchiveProtocol::LangsmithRun, None),
                &single,
                &tombstoned(doomed)
            )
            .unwrap(),
            Scrubbed::Removed
        );
    }

    #[test]
    fn a_patch_without_identity_is_covered_by_its_run() {
        let run = RunId::new_v7();
        let mut env = envelope(ArchiveProtocol::LangsmithPatch, None);
        env.path = format!("/langsmith/runs/{run}");
        let body = serde_json::to_vec(&json!({"outputs": {"a": 1}})).unwrap();
        let by_run = Tombstoned {
            traces: HashSet::new(),
            runs: [run].into(),
            feedback: HashSet::new(),
        };
        assert_eq!(
            scrub_single(&env, &body, &by_run).unwrap(),
            Scrubbed::Removed
        );
        assert_eq!(
            scrub_single(&env, &body, &Tombstoned::default()).unwrap(),
            Scrubbed::Unchanged
        );
    }

    #[test]
    fn a_multipart_body_keeps_every_part_with_empty_bytes() {
        let (doomed, kept) = (RunId::new_v7(), RunId::new_v7());
        let form = Multipart::new();
        let content_type = form.content_type();
        let body = form
            .json(&format!("post.{doomed}"), &post(doomed))
            .part(
                &format!("post.{doomed}.inputs"),
                "application/json",
                b"{\"secret\":\"bye\"}",
            )
            .part(
                &format!("attachment.{doomed}.a"),
                "text/plain",
                b"bye-attachment",
            )
            .json(&format!("post.{kept}"), &post(kept))
            .finish();
        let scrubbed = scrub_multipart(
            envelope(ArchiveProtocol::LangsmithMultipart, Some(content_type)),
            &body,
            &tombstoned(doomed),
        )
        .unwrap();
        let Scrubbed::Replaced(record) = scrubbed else {
            panic!("{scrubbed:?}")
        };
        assert_eq!(record.envelope.scrubbed_ops, vec![0]);
        let text = String::from_utf8_lossy(&record.body);
        assert!(!text.contains("bye-attachment"), "{text}");
        assert_eq!(text.matches(&format!("post.{doomed}")).count(), 2, "{text}");
        assert!(text.contains(&format!("attachment.{doomed}.a")), "{text}");
        assert_eq!(
            text.matches("bye").count(),
            1,
            "the kept op's input stays: {text}"
        );
    }

    #[test]
    fn a_multipart_body_holding_only_covered_feedback_is_rewritten() {
        let (doomed, kept) = (RunId::new_v7(), RunId::new_v7());
        let (covered, other) = (FeedbackId::new_v7(), FeedbackId::new_v7());
        let form = Multipart::new();
        let content_type = form.content_type();
        let body = form
            .json(
                &format!("feedback.{covered}"),
                &json!({"run_id": doomed.to_string(), "key": "k", "comment": "SECRET-NOTE"}),
            )
            .json(
                &format!("feedback.{other}"),
                &json!({"run_id": kept.to_string(), "key": "k", "comment": "kept-note"}),
            )
            .finish();
        let by_run = Tombstoned {
            traces: HashSet::new(),
            runs: [doomed].into(),
            feedback: HashSet::new(),
        };
        let scrubbed = scrub_multipart(
            envelope(
                ArchiveProtocol::LangsmithMultipart,
                Some(content_type.clone()),
            ),
            &body,
            &by_run,
        )
        .unwrap();
        let Scrubbed::Replaced(record) = scrubbed else {
            panic!("{scrubbed:?}")
        };
        let text = String::from_utf8_lossy(&record.body);
        assert!(!text.contains("SECRET-NOTE"), "{text}");
        assert!(text.contains("kept-note"), "{text}");
        assert!(text.contains(&format!("feedback.{covered}")), "{text}");
        assert!(
            text.contains(&doomed.to_string()),
            "the stub keeps what it names"
        );
        // A form of feedback with nothing else to keep goes whole.
        let alone_form = Multipart::new();
        let alone_type = alone_form.content_type();
        let alone = alone_form
            .json(
                &format!("feedback.{covered}"),
                &json!({"run_id": doomed.to_string(), "key": "k", "comment": "SECRET-NOTE"}),
            )
            .finish();
        assert_eq!(
            scrub_multipart(
                envelope(ArchiveProtocol::LangsmithMultipart, Some(alone_type)),
                &alone,
                &by_run,
            )
            .unwrap(),
            Scrubbed::Removed
        );
    }

    #[test]
    fn an_update_of_deleted_feedback_goes_by_its_id() {
        let id = FeedbackId::new_v7();
        let mut env = envelope(ArchiveProtocol::LangsmithFeedbackUpdate, None);
        env.path = format!("/langsmith/feedback/{id}");
        let body = serde_json::to_vec(&json!({"comment": "SECRET-EDIT"})).unwrap();
        let named = Tombstoned {
            traces: HashSet::new(),
            runs: HashSet::new(),
            feedback: [id].into(),
        };
        assert_eq!(
            scrub_decoded(env.clone(), &body, &named).unwrap(),
            Scrubbed::Removed
        );
        assert_eq!(
            scrub_decoded(env, &body, &Tombstoned::default()).unwrap(),
            Scrubbed::Unchanged
        );
    }

    #[test]
    fn feedback_records_of_covered_traces_go() {
        let run = RunId::new_v7();
        let body = serde_json::to_vec(&json!({"op": "create", "version": 1,
            "feedback": {"run_id": run.to_string(), "trace_id": run.to_string(), "key": "k"}}))
        .unwrap();
        assert_eq!(
            scrub_decoded(
                envelope(ArchiveProtocol::OrreryFeedback, None),
                &body,
                &tombstoned(run)
            )
            .unwrap(),
            Scrubbed::Removed
        );
        assert_eq!(
            scrub_decoded(
                envelope(ArchiveProtocol::OrreryFeedback, None),
                &body,
                &Tombstoned::default()
            )
            .unwrap(),
            Scrubbed::Unchanged
        );
    }
}
