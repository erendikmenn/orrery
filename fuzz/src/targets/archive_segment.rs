//! F-12: archive segments: corrupt ones are errors, and encode ∘ decode is
//! the identity.

use std::io::Write as _;

use arbitrary::{Result, Unstructured};
use bytes::Bytes;
use orrery_blob::archive::MAX_ENVELOPE_BYTES;
use orrery_blob::fuzzing::{decode_segment, encode_segment};
use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord, BlobError};
use orrery_core::ids::{RequestId, WorkspaceId};
use orrery_core::time::Timestamp;

const WORKSPACE: uuid::Uuid = uuid::Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

fn workspace() -> WorkspaceId {
    WorkspaceId::from_uuid(WORKSPACE)
}

/// Up to three positions under 4,097, sorted and unique, as an envelope
/// holds them.
fn positions(u: &mut Unstructured<'_>) -> Result<Vec<u32>> {
    let mut positions: Vec<u32> = (0..u.int_in_range(0..=3_u8)?)
        .map(|_| u.int_in_range(0..=4_096))
        .collect::<Result<_>>()?;
    positions.sort_unstable();
    positions.dedup();
    Ok(positions)
}

fn envelope(u: &mut Unstructured<'_>) -> Result<ArchiveEnvelope> {
    let positions = positions(u)?;
    let text = |u: &mut Unstructured<'_>| -> Result<String> {
        let text: &str = u.arbitrary()?;
        Ok(text.to_owned())
    };
    Ok(ArchiveEnvelope {
        request_id: RequestId::from_uuid(uuid::Uuid::from_u128(u.arbitrary()?)),
        received_at: Timestamp::from_micros(u.int_in_range(0..=4_000_000_000_000_000)?),
        workspace_id: workspace(),
        protocol: *u.choose(&[
            ArchiveProtocol::LangsmithMultipart,
            ArchiveProtocol::LangsmithBatch,
            ArchiveProtocol::LangsmithRun,
            ArchiveProtocol::LangsmithPatch,
        ])?,
        path: text(u)?,
        content_type: if u.arbitrary()? { Some(text(u)?) } else { None },
        content_encoding: if u.arbitrary()? { Some(text(u)?) } else { None },
        project_hint: if u.arbitrary()? { Some(text(u)?) } else { None },
        seq_base: u.arbitrary()?,
        seq_count: u.arbitrary()?,
        mapping_rules: u.arbitrary()?,
        rejected_feedback: positions,
        feedback_materialized: u.arbitrary()?,
        redacted_keys: (0..u.int_in_range(0..=3_u8)?)
            .map(|_| text(u))
            .collect::<Result<_>>()?,
        scrubbed_ops: self::positions(u)?,
        scrubbed: u.arbitrary()?,
    })
}

fn checked(outcome: std::result::Result<Vec<ArchiveRecord>, BlobError>) -> Option<Vec<ArchiveRecord>> {
    match outcome {
        Ok(records) => {
            assert!(records.iter().all(|r| r.envelope.workspace_id == workspace()));
            Some(records)
        }
        Err(err) => {
            assert!(matches!(err, BlobError::Corrupt(_)), "{err:?}");
            None
        }
    }
}

/// An envelope is refused only for its limit, and only with text that can
/// reach it: JSON writes a byte of text as at most six (`\u0001`), and the
/// rest of an envelope, its two bitmaps of positions up to 4,096 and the
/// quotes of three redacted keys included, is under 3 KiB.
fn assert_refused_for_its_size(envelope: &ArchiveEnvelope, err: &BlobError) {
    assert!(
        matches!(err, BlobError::TooLarge { limit } if *limit == MAX_ENVELOPE_BYTES as u64),
        "{err:?}"
    );
    let text = envelope.path.len()
        + [&envelope.content_type, &envelope.content_encoding, &envelope.project_hint]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>()
        + envelope.redacted_keys.iter().map(String::len).sum::<usize>();
    assert!(6 * text + 3_072 > MAX_ENVELOPE_BYTES, "{text} bytes of text refused");
}

fn identity(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let count = u.int_in_range(0..=4_u8)?;
    let mut records = Vec::new();
    for _ in 0..count {
        let envelope = envelope(&mut u)?;
        let body: &[u8] = u.arbitrary()?;
        records.push(ArchiveRecord { envelope, body: Bytes::copy_from_slice(body) });
    }
    let mut wire: Vec<(Vec<u8>, Bytes)> = Vec::new();
    for record in &records {
        match record.envelope.to_json() {
            Ok(json) => wire.push((json, record.body.clone())),
            // Refused at write, as a request's 413: no segment holds it.
            Err(err) => {
                assert_refused_for_its_size(&record.envelope, &err);
                return Ok(());
            }
        }
    }
    let mut compressed = encode_segment(&wire, 1).unwrap();
    let decoded = decode_segment(&compressed, workspace()).expect("a segment decodes");
    assert_eq!(decoded, records);

    // A segment read for another workspace is refused record by record.
    if !records.is_empty() {
        let other = WorkspaceId::from_uuid(uuid::Uuid::from_u128(7));
        assert!(decode_segment(&compressed, other).is_err());
    }

    // A flipped bit never reads as different records: the frame has a
    // checksum, so it is an error or, in padding, the same records.
    if !compressed.is_empty() {
        let at = usize::from(u.arbitrary::<u16>()?) % compressed.len();
        compressed[at] ^= 1 << u.int_in_range(0..=7_u8)?;
        if let Some(read) = checked(decode_segment(&compressed, workspace())) {
            assert_eq!(read, records, "a corrupt segment read as other records");
        }
    }
    Ok(())
}

/// A zstd frame around the input: mutations reach the record framing.
fn framed(data: &[u8]) {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
    encoder.write_all(data).unwrap();
    let frame = encoder.finish().unwrap();
    let _ = checked(decode_segment(&frame, workspace()));
}

pub fn run(data: &[u8]) {
    let _ = checked(decode_segment(data, workspace()));
    framed(data);
    let _ = identity(data);
}
