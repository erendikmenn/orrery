//! Multipart bodies read part by part with bounded memory, for
//! `POST /runs/multipart` and the multipart example writes
//! (`docs/contracts/langsmith-compat.md` sections 4.4 and 7.2).
//!
//! The parser (`multer`) appends every chunk its body stream has ready to
//! one buffer before it looks at it, and keeps it until it finds what it
//! looks for: the first boundary, the end of a part's headers, part data
//! to hand out. That buffer is outside any memory reservation. A body
//! decoded from gzip or zstd is always ready, so the parser held all of
//! it at once; and a body that opens a part's headers and never closes
//! them made it hold up to the whole decoded body (256 MiB, from a 250 KB
//! gzip body) and rescan it on every chunk. [`Parts`] bounds both: the
//! parser gets one chunk per poll, so it hands out part data chunk by
//! chunk, and [`Framing`] follows the body's grammar ahead of the parser,
//! so a body whose bytes outside part data exceed [`MAX_ENVELOPE_BYTES`]
//! before any part is refused as unreadable, at exactly that many bytes
//! however the body is chunked.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;

use crate::error::IngestError;

/// The most bytes a multipart body may hold outside part data before the
/// data of each part: a preamble, the line break and boundary, part headers
/// through their blank line.
pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

/// The content type of an attachment that names none.
pub const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// The longest content type an attachment may have: it is stored with the
/// attachment and travels in its signed URLs, whose tokens are bounded
/// (4,096 characters), so a longer one made URLs that never worked.
pub const MAX_CONTENT_TYPE_BYTES: usize = 255;

/// A pattern looked for across the chunks of a stream.
#[derive(Debug)]
struct Seek {
    pattern: Vec<u8>,
    /// The last bytes seen, which a match may start in.
    tail: Vec<u8>,
}

impl Seek {
    fn new(pattern: Vec<u8>) -> Self {
        Self {
            pattern,
            tail: Vec::new(),
        }
    }

    /// How much of `chunk` the first match ends at, if it ends in `chunk`.
    fn end_in(&mut self, chunk: &[u8]) -> Option<usize> {
        let keep = self.pattern.len().saturating_sub(1);
        let head = chunk.get(..keep.min(chunk.len())).unwrap_or(chunk);
        let seam = [self.tail.as_slice(), head].concat();
        let found = memchr::memmem::find(&seam, &self.pattern)
            .map(|at| at + self.pattern.len() - self.tail.len())
            .or_else(|| {
                memchr::memmem::find(chunk, &self.pattern).map(|at| at + self.pattern.len())
            });
        if found.is_some() {
            self.tail.clear();
        } else {
            self.tail.extend_from_slice(
                chunk
                    .get(chunk.len().saturating_sub(keep)..)
                    .unwrap_or(chunk),
            );
            let excess = self.tail.len().saturating_sub(keep);
            self.tail.drain(..excess);
        }
        found
    }
}

/// Where the scan of a body stands. The stages and their order follow the
/// parser, so both end part headers and part data at the same bytes.
#[derive(Debug)]
enum Stage {
    /// Before the first boundary.
    Preamble(Seek),
    /// Just after a boundary: `--` ends the body (the flag: one dash seen).
    BoundaryEnd(bool),
    /// In the rest of a boundary's line.
    BoundaryLine(Seek),
    /// In a part's headers.
    Headers(Seek),
    /// In a part's data, up to the line break and boundary that end it.
    Data(Seek),
    /// After the closing boundary, which the parser does not read past.
    Closed,
}

/// Measures a body's bytes outside part data, chunk by chunk.
#[derive(Debug)]
struct Framing {
    stage: Stage,
    /// The line break and boundary that end a part's data.
    delimiter: Vec<u8>,
    /// Bytes outside part data since the last part data.
    size: usize,
}

impl Framing {
    fn new(boundary: &str) -> Self {
        Self {
            stage: Stage::Preamble(Seek::new(format!("--{boundary}").into_bytes())),
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            size: 0,
        }
    }

    /// Adds `bytes` outside part data; fails beyond [`MAX_ENVELOPE_BYTES`].
    fn count(&mut self, bytes: usize) -> Result<(), IngestError> {
        self.size += bytes;
        if self.size > MAX_ENVELOPE_BYTES {
            return Err(IngestError::Unreadable(
                "a multipart boundary or part headers take more than 64 KiB",
            ));
        }
        Ok(())
    }

    /// The stage after the pattern of the current one ended.
    fn next_stage(&mut self) -> Result<Stage, IngestError> {
        Ok(match self.stage {
            Stage::Preamble(_) => Stage::BoundaryEnd(false),
            Stage::BoundaryLine(_) => Stage::Headers(Seek::new(b"\r\n\r\n".to_vec())),
            Stage::Headers(_) => {
                self.size = 0;
                Stage::Data(Seek::new(self.delimiter.clone()))
            }
            Stage::Data(_) => {
                self.count(self.delimiter.len())?;
                Stage::BoundaryEnd(false)
            }
            Stage::BoundaryEnd(_) | Stage::Closed => Stage::Closed,
        })
    }

    /// Follows `chunk`, the next bytes of the body.
    fn scan(&mut self, mut chunk: &[u8]) -> Result<(), IngestError> {
        while let Some(first) = chunk.first() {
            let (seek, framing) = match &mut self.stage {
                Stage::Closed => return Ok(()),
                Stage::BoundaryEnd(dash) => {
                    // Not a dash: the byte belongs to the boundary's line
                    // (its line break, as a rule), like in the parser.
                    self.stage = match (*dash, *first == b'-') {
                        (false, true) => Stage::BoundaryEnd(true),
                        (true, true) => Stage::Closed,
                        _ => {
                            self.stage = Stage::BoundaryLine(Seek::new(b"\r\n".to_vec()));
                            continue;
                        }
                    };
                    self.count(1)?;
                    chunk = chunk.get(1..).unwrap_or_default();
                    continue;
                }
                Stage::Preamble(seek) | Stage::BoundaryLine(seek) | Stage::Headers(seek) => {
                    (seek, true)
                }
                Stage::Data(seek) => (seek, false),
            };
            let Some(end) = seek.end_in(chunk) else {
                return if framing {
                    self.count(chunk.len())
                } else {
                    Ok(())
                };
            };
            if framing {
                self.count(end)?;
            }
            self.stage = self.next_stage()?;
            chunk = chunk.get(end..).unwrap_or_default();
        }
        Ok(())
    }
}

/// A body stream that has at most one chunk ready per poll of the parser
/// and refuses a chunk that exceeds the framing limit.
struct OneChunkAtATime<'r> {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, IngestError>> + Send + 'r>>,
    /// A chunk was just handed out: the next poll yields to the parser.
    handed: bool,
    framing: Framing,
}

impl Stream for OneChunkAtATime<'_> {
    type Item = Result<Bytes, IngestError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.handed {
            // The parser reads chunks until none is ready: make it look at
            // this one first. It polls again at once.
            this.handed = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.handed = true;
                Poll::Ready(Some(this.framing.scan(&chunk).map(|()| chunk)))
            }
            other => other,
        }
    }
}

/// A multipart body read part by part, with what it holds outside part data
/// bounded ([`MAX_ENVELOPE_BYTES`]).
pub struct Parts<'r> {
    inner: multer::Multipart<'r>,
}

impl std::fmt::Debug for Parts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").finish_non_exhaustive()
    }
}

impl<'r> Parts<'r> {
    /// The parts of `body` (decoded chunks), separated by `boundary`.
    pub fn new<S>(body: S, boundary: impl Into<String>) -> Self
    where
        S: Stream<Item = Result<Bytes, IngestError>> + Send + 'r,
    {
        let boundary = boundary.into();
        let body = OneChunkAtATime {
            inner: Box::pin(body),
            handed: false,
            framing: Framing::new(&boundary),
        };
        Self {
            inner: multer::Multipart::new(body, boundary),
        }
    }

    /// The next part; `None` after the last.
    pub async fn next_part(&mut self) -> Result<Option<Part<'r>>, multer::Error> {
        let field = self.inner.next_field().await?;
        Ok(field.map(|field| Part { field }))
    }
}

/// One part of a [`Parts`] body.
pub struct Part<'r> {
    field: multer::Field<'r>,
}

impl std::fmt::Debug for Part<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Part")
            .field("name", &self.field.name())
            .finish_non_exhaustive()
    }
}

impl Part<'_> {
    /// The part's name, if it has one.
    pub fn name(&self) -> Option<&str> {
        self.field.name()
    }

    /// The content type of an attachment part: its media type and
    /// parameters, without the `length` parameter the SDKs add;
    /// [`DEFAULT_CONTENT_TYPE`] when it names none, `None` when it is
    /// longer than [`MAX_CONTENT_TYPE_BYTES`].
    pub fn attachment_content_type(&self) -> Option<String> {
        let Some(mime) = self.field.content_type() else {
            return Some(DEFAULT_CONTENT_TYPE.to_owned());
        };
        let mut text = mime.essence_str().to_owned();
        for (name, value) in mime.params() {
            if name.as_str() != "length" {
                text.push_str("; ");
                text.push_str(name.as_str());
                text.push('=');
                text.push_str(value.as_str());
            }
        }
        (text.len() <= MAX_CONTENT_TYPE_BYTES).then_some(text)
    }

    /// The part's position in the body (0-based).
    pub fn index(&self) -> usize {
        self.field.index()
    }

    /// The next chunk of the part's data; `None` after the last.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, multer::Error> {
        self.field.chunk().await
    }
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use orrery_blob::keys;
    use orrery_blob::signed_url::{MAX_TOKEN_LEN, UrlSigner};
    use orrery_core::ids::{
        DatasetId, EventId, ExampleId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope,
    };
    use orrery_core::run::{Attachment, RunIdentity};
    use orrery_core::secret::SecretBytes;
    use orrery_core::time::Timestamp;

    use super::*;

    /// `body` in chunks of `size` bytes.
    fn chunked(body: &[u8], size: usize) -> impl Stream<Item = Result<Bytes, IngestError>> {
        let chunks: Vec<Result<Bytes, IngestError>> = body
            .chunks(size)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();
        stream::iter(chunks)
    }

    #[test]
    fn the_longest_content_type_stored_fits_a_signed_url() {
        // At the limit, with every byte at its widest in JSON (six for a
        // control byte), on the longest key of each kind: a stored attachment
        // always gets a URL that verifies.
        let scope = WorkspaceScope::new(WorkspaceId::new_v7());
        let identity = RunIdentity {
            workspace_id: scope.workspace_id(),
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            run_id: RunId::new_v7(),
            start_time: Timestamp::from_micros(1_700_000_000_000_000),
        };
        let content_type = "\u{1}".repeat(MAX_CONTENT_TYPE_BYTES);
        let signer = UrlSigner::new(&SecretBytes::new(vec![1; 32])).unwrap();
        for key in [
            keys::attachment_key(&identity, EventId::new_v7(), u32::MAX),
            keys::example_attachment_key(
                &scope,
                DatasetId::new_v7(),
                ExampleId::new_v7(),
                uuid::Uuid::from_u128(u128::MAX),
                u32::MAX,
            ),
        ] {
            let attachment = Attachment {
                name: "n".repeat(orrery_core::dataset::MAX_ATTACHMENT_NAME_BYTES),
                content_type: content_type.clone(),
                size_bytes: u64::MAX,
                blake3: "0".repeat(64),
                blob_key: key.clone(),
            };
            for token in [
                signer.sign(&scope, &key, &content_type, i64::MAX),
                signer.sign_attachment(&scope, &attachment, i64::MAX),
            ] {
                assert!(token.len() <= MAX_TOKEN_LEN, "{}", token.len());
                let authorized = signer.verify(&token, 0).unwrap();
                assert_eq!(authorized.key, key);
                assert_eq!(authorized.content_type, content_type);
            }
        }
    }

    /// Reads every part, returning the names and data sizes.
    async fn read(body: Vec<u8>, size: usize) -> Result<Vec<(String, usize)>, multer::Error> {
        let mut parts = Parts::new(chunked(&body, size), "XbX");
        let mut read = Vec::new();
        while let Some(mut part) = parts.next_part().await? {
            let name = part.name().unwrap_or_default().to_owned();
            let mut bytes = 0;
            while let Some(chunk) = part.chunk().await? {
                bytes += chunk.len();
            }
            read.push((name, bytes));
        }
        Ok(read)
    }

    fn part(name: &str, data: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "--XbX\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
             Content-Type: application/json\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
        out
    }

    fn unreadable(err: &multer::Error) -> bool {
        matches!(err, multer::Error::StreamReadFailed(inner)
            if matches!(inner.downcast_ref::<IngestError>(), Some(IngestError::Unreadable(_))))
    }

    /// A part whose headers bring the framing before its data to `size`
    /// bytes, counting `before` (what precedes the part's headers).
    fn framed(name: &str, before: usize, size: usize, data: &[u8]) -> Vec<u8> {
        let open =
            format!("--XbX\r\nContent-Disposition: form-data; name=\"{name}\"\r\nX-Padding: ");
        let padding = size - before - open.len() - "\r\n\r\n".len();
        let mut out = open.into_bytes();
        out.extend(vec![b'x'; padding]);
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(data);
        out
    }

    #[tokio::test]
    async fn the_framing_ceiling_is_exact_for_every_part_and_chunk_size() {
        let close = b"\r\n--XbX--\r\n";
        for size in [100, 8 * 1024, MAX_ENVELOPE_BYTES, 1 << 20] {
            // Before the first part, whatever else the last chunk holds.
            let mut first = framed("a", 0, MAX_ENVELOPE_BYTES, b"{}");
            first.extend_from_slice(close);
            assert_eq!(
                read(first, size).await.unwrap(),
                [("a".to_owned(), 2)],
                "{size}"
            );
            let mut over = framed("a", 0, MAX_ENVELOPE_BYTES + 1, b"{}");
            over.extend_from_slice(close);
            let err = read(over, size).await.unwrap_err();
            assert!(unreadable(&err), "{size}: {err:?}");

            // Before a later part: the line break before the boundary counts.
            let later = |framing: usize| {
                let mut body = part("a", b"{}");
                body.truncate(body.len() - 2);
                body.extend_from_slice(b"\r\n");
                body.extend(framed("b", 2, framing, b"[]"));
                body.extend_from_slice(close);
                body
            };
            assert_eq!(
                read(later(MAX_ENVELOPE_BYTES), size).await.unwrap(),
                [("a".to_owned(), 2), ("b".to_owned(), 2)],
                "{size}"
            );
            let err = read(later(MAX_ENVELOPE_BYTES + 1), size).await.unwrap_err();
            assert!(unreadable(&err), "{size}: {err:?}");

            // Data that looks like framing is data, and the epilogue is ignored.
            let mut quiet = part("a", b"\r\n\r\n--XbY\r\n\r\n");
            quiet.extend_from_slice(b"--XbX--\r\n");
            quiet.extend(vec![b'e'; 2 * MAX_ENVELOPE_BYTES]);
            assert_eq!(
                read(quiet, size).await.unwrap(),
                [("a".to_owned(), 13)],
                "{size}"
            );
        }

        // Patterns split across the smallest chunks. The parser rescans its
        // buffer per chunk, so these sizes follow the framing alone.
        let scan = |body: &[u8], size: usize| {
            let mut framing = Framing::new("XbX");
            body.chunks(size)
                .try_for_each(|chunk| framing.scan(chunk))
                .is_ok()
        };
        let mut exact = framed("a", 0, MAX_ENVELOPE_BYTES, b"\r\n--XbY");
        exact.extend_from_slice(b"\r\n");
        exact.extend(framed("b", 2, MAX_ENVELOPE_BYTES, b"{}"));
        exact.extend_from_slice(close);
        let mut over = exact.clone();
        over.splice(10_000..10_000, *b"y");
        for size in [1, 2, 3, 7] {
            assert!(scan(&exact, size), "{size}");
            assert!(!scan(&over, size), "{size}");
        }
    }

    #[tokio::test]
    async fn parts_with_a_single_header_keep_their_data_out_of_the_framing() {
        // One header, as Go's CreateFormField, curl -F and requests send:
        // the blank line follows the only header line, and the data after
        // it is data however large.
        let data = vec![b'x'; 3 * MAX_ENVELOPE_BYTES];
        let mut single = b"--XbX\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n".to_vec();
        single.extend_from_slice(&data);
        single
            .extend_from_slice(b"\r\n--XbX\r\nContent-Disposition: form-data; name=\"b\"\r\n\r\n");
        single.extend_from_slice(&data);
        single.extend_from_slice(b"\r\n--XbX--\r\n");
        for size in [100, 8 * 1024, MAX_ENVELOPE_BYTES, 1 << 20] {
            assert_eq!(
                read(single.clone(), size).await.unwrap(),
                [("a".to_owned(), data.len()), ("b".to_owned(), data.len())],
                "{size}"
            );
        }

        // Boundary-line bytes split at every position, with transport
        // padding too, as the framing sees them alone.
        let scan = |body: &[u8], size: usize| {
            let mut framing = Framing::new("XbX");
            body.chunks(size)
                .try_for_each(|chunk| framing.scan(chunk))
                .is_ok()
        };
        let mut padded = b"--XbX \t\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n".to_vec();
        padded.extend_from_slice(&data);
        padded.extend_from_slice(b"\r\n--XbX--\r\n");
        for size in [1, 2, 3, 7] {
            assert!(scan(&single, size), "{size}");
            assert!(scan(&padded, size), "{size}");
        }

        // A part with no header line at all has no blank line after headers
        // for the parser either: it looks on through the data, so the
        // framing bound still applies to what it would hold.
        let mut bare = b"--XbX\r\n\r\n".to_vec();
        bare.extend_from_slice(&data);
        bare.extend_from_slice(b"\r\n--XbX--\r\n");
        for size in [1, 7, 8 * 1024] {
            assert!(!scan(&bare, size), "{size}");
        }
    }

    #[tokio::test]
    async fn large_parts_are_read_and_large_envelopes_refused() {
        // Part data of any size passes, in small chunks or large ones.
        let mut body = part("a", &vec![b'x'; 3 * MAX_ENVELOPE_BYTES]);
        body.extend(part("b", b"{}"));
        body.extend_from_slice(b"--XbX--\r\n");
        for size in [100, 8 * 1024, 1 << 20] {
            assert_eq!(
                read(body.clone(), size).await.unwrap(),
                [
                    ("a".to_owned(), 3 * MAX_ENVELOPE_BYTES),
                    ("b".to_owned(), 2)
                ]
            );
        }

        // An always-ready body (a decoded one) is handed out chunk by
        // chunk (the parser keeps a possible boundary's bytes back for the
        // next one), not held whole.
        let mut parts = Parts::new(chunked(&body, 8 * 1024), "XbX");
        let mut first = parts.next_part().await.unwrap().unwrap();
        let mut largest = 0;
        while let Some(chunk) = first.chunk().await.unwrap() {
            largest = largest.max(chunk.len());
        }
        assert!(largest <= 2 * 8 * 1024, "{largest}");

        // Headers that never end are refused once they exceed the bound,
        // long before the body ends.
        let mut endless = b"--XbX\r\nContent-Disposition: form-data; name=\"".to_vec();
        endless.extend(vec![b'n'; 4 << 20]);
        let err = read(endless, 8 * 1024).await.unwrap_err();
        assert!(unreadable(&err), "{err:?}");

        // So is a preamble before the first boundary.
        let mut preamble = vec![b'p'; 2 * MAX_ENVELOPE_BYTES];
        preamble.extend(part("a", b"{}"));
        preamble.extend_from_slice(b"--XbX--\r\n");
        let err = read(preamble, 8 * 1024).await.unwrap_err();
        assert!(unreadable(&err), "{err:?}");

        // Content types longer than signed URLs carry are refused.
        let typed = |content_type: String| {
            format!(
                "--XbX\r\nContent-Disposition: form-data; name=\"a\"\r\n\
                 Content-Type: {content_type}\r\n\r\nx\r\n--XbX--\r\n"
            )
            .into_bytes()
        };
        for (content_type, expected) in [
            (
                "text/plain; length=3".to_owned(),
                Some("text/plain".to_owned()),
            ),
            (
                format!("text/plain; p={}", "x".repeat(MAX_CONTENT_TYPE_BYTES)),
                None,
            ),
        ] {
            let body = typed(content_type);
            let mut parts = Parts::new(chunked(&body, 1 << 10), "XbX");
            let part = parts.next_part().await.unwrap().unwrap();
            assert_eq!(part.attachment_content_type(), expected);
        }

        // Errors of the body pass through unchanged.
        let failing = stream::iter(vec![Err::<Bytes, _>(IngestError::BodyStalled)]);
        let mut parts = Parts::new(failing, "XbX");
        let err = parts.next_part().await.unwrap_err();
        assert!(
            matches!(&err, multer::Error::StreamReadFailed(inner)
                if matches!(inner.downcast_ref::<IngestError>(), Some(IngestError::BodyStalled))),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn parts_debug_by_name_and_know_their_position() {
        let body = b"--XbX\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n\
            --XbX\r\nContent-Disposition: form-data; name=\"b\"\r\n\r\n2\r\n--XbX--\r\n";
        let mut parts = Parts::new(chunked(body, 7), "XbX");
        assert_eq!(format!("{parts:?}"), "Parts { .. }");
        let mut seen = Vec::new();
        while let Some(mut part) = parts.next_part().await.unwrap() {
            seen.push((format!("{part:?}"), part.index()));
            while part.chunk().await.unwrap().is_some() {}
        }
        assert_eq!(
            seen,
            [
                (r#"Part { name: Some("a"), .. }"#.to_owned(), 0),
                (r#"Part { name: Some("b"), .. }"#.to_owned(), 1),
            ]
        );
    }
}
