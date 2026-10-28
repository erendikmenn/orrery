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
//! chunk, and once more than [`MAX_ENVELOPE_BYTES`] arrived since it last
//! handed out a part or part data, the body is refused as unreadable.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;

use crate::error::IngestError;

/// The most bytes a multipart body may hold outside part data before the
/// parser hands out the next part (a preamble, a boundary, part headers),
/// besides the chunk that arrives last.
pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

/// The content type of an attachment that names none.
pub const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// The longest content type an attachment may have: it is stored with the
/// attachment and travels in its signed URLs, whose tokens are bounded
/// (4,096 characters), so a longer one made URLs that never worked.
pub const MAX_CONTENT_TYPE_BYTES: usize = 255;

/// Bytes that reached the parser since it last handed out a part or part
/// data.
#[derive(Clone, Debug, Default)]
struct Unparsed(Arc<AtomicUsize>);

impl Unparsed {
    /// Counts `bytes` more; fails when the bytes counted before them
    /// already exceeded [`MAX_ENVELOPE_BYTES`].
    fn arrived(&self, bytes: usize) -> Result<(), IngestError> {
        let before = self.0.fetch_add(bytes, Ordering::Relaxed);
        if before > MAX_ENVELOPE_BYTES {
            return Err(IngestError::Unreadable(
                "a multipart boundary or part headers take more than 64 KiB",
            ));
        }
        Ok(())
    }

    /// The parser handed out what it held.
    fn handed_out(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

/// A body stream that has at most one chunk ready per poll of the parser
/// and counts the bytes it hands to it.
struct OneChunkAtATime<'r> {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, IngestError>> + Send + 'r>>,
    /// A chunk was just handed out: the next poll yields to the parser.
    handed: bool,
    unparsed: Unparsed,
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
                Poll::Ready(Some(this.unparsed.arrived(chunk.len()).map(|()| chunk)))
            }
            other => other,
        }
    }
}

/// A multipart body read part by part, with what the parser holds outside
/// part data bounded ([`MAX_ENVELOPE_BYTES`]).
pub struct Parts<'r> {
    inner: multer::Multipart<'r>,
    unparsed: Unparsed,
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
        let unparsed = Unparsed::default();
        let body = OneChunkAtATime {
            inner: Box::pin(body),
            handed: false,
            unparsed: unparsed.clone(),
        };
        Self {
            inner: multer::Multipart::new(body, boundary),
            unparsed,
        }
    }

    /// The next part; `None` after the last.
    pub async fn next_part(&mut self) -> Result<Option<Part<'r>>, multer::Error> {
        let field = self.inner.next_field().await?;
        self.unparsed.handed_out();
        Ok(field.map(|field| Part {
            field,
            unparsed: self.unparsed.clone(),
        }))
    }
}

/// One part of a [`Parts`] body.
pub struct Part<'r> {
    field: multer::Field<'r>,
    unparsed: Unparsed,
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
        let chunk = self.field.chunk().await?;
        if chunk.is_some() {
            self.unparsed.handed_out();
        }
        Ok(chunk)
    }
}

#[cfg(test)]
mod tests {
    use futures_util::stream;

    use super::*;

    /// `body` in chunks of `size` bytes.
    fn chunked(body: &[u8], size: usize) -> impl Stream<Item = Result<Bytes, IngestError>> {
        let chunks: Vec<Result<Bytes, IngestError>> = body
            .chunks(size)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();
        stream::iter(chunks)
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
}
