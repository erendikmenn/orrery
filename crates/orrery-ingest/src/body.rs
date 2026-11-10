//! Request bodies: reading them within limits and decoding their
//! `Content-Encoding` (`docs/contracts/langsmith-compat.md` sections 2.1
//! and 4.4).
//!
//! The raw body is read completely before it is decoded: the archive
//! stores it as received, so it has to be held anyway, and a chunked body
//! (the JS SDK's gzip stream) has no length to check up front. It is
//! capped at [`BodyLimits::max_body_bytes`] and charged to the memory
//! budget as it arrives. Decoding is streamed from the raw bytes and
//! capped at [`BodyLimits::max_decoded_bytes`], so a decompression bomb
//! fails after that many bytes instead of exhausting memory, and a zstd
//! frame may not ask for a window larger than
//! 2^[`BodyLimits::zstd_window_log_max`] bytes. A body whose next chunk
//! does not arrive within [`BodyLimits::idle_timeout`], or that is not
//! complete within [`BodyLimits::read_timeout`], is abandoned, so a
//! stalled or trickling client cannot hold its reservation.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_compression::tokio::bufread::{GzipDecoder, ZstdDecoder};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt as _};
use tokio_util::io::ReaderStream;

use crate::budget::Reservation;
use crate::error::IngestError;

/// The size of decoded chunks handed to the multipart parser.
const DECODED_CHUNK_BYTES: usize = 64 * 1024;
/// The longest a body refused for lack of memory is read on (and
/// discarded) so that its client gets the 429.
const DRAIN_DEADLINE: Duration = Duration::from_secs(10);

/// Size limits of request bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyLimits {
    /// The most bytes a body may have as sent (compressed or not).
    pub max_body_bytes: usize,
    /// The most bytes a body may decompress to.
    pub max_decoded_bytes: usize,
    /// The largest zstd window (as a power of two) a body may use.
    pub zstd_window_log_max: u32,
    /// The longest wait for the next chunk of a body.
    pub idle_timeout: Duration,
    /// The longest a whole body may take to arrive: a client trickling a
    /// byte now and then never trips the idle timeout, but must not hold
    /// its reservation (and its connection) for ever.
    pub read_timeout: Duration,
}

impl Default for BodyLimits {
    fn default() -> Self {
        Self {
            max_body_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 256 * 1024 * 1024,
            // 8 MiB: what zstd's levels 1 to 19 use for a stream of
            // unknown size; only "ultra" levels need more.
            zstd_window_log_max: 23,
            idle_timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(120),
        }
    }
}

/// The `Content-Encoding` of a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentEncoding {
    /// Not compressed.
    Identity,
    /// gzip (the JS SDK's streamed multipart bodies).
    Gzip,
    /// zstd (the Python SDK's multipart bodies).
    Zstd,
}

impl ContentEncoding {
    /// The encoding named by a `Content-Encoding` header (absent is
    /// identity). Several encodings, or another one, are refused.
    pub fn from_header(value: Option<&str>) -> Result<Self, IngestError> {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(Self::Identity);
        };
        match value.to_ascii_lowercase().as_str() {
            "identity" => Ok(Self::Identity),
            "gzip" | "x-gzip" => Ok(Self::Gzip),
            "zstd" => Ok(Self::Zstd),
            _ => Err(IngestError::UnsupportedEncoding),
        }
    }
}

/// Reads a whole body from `stream`: at most `limits.max_body_bytes`,
/// reserved in `reservation` as they arrive (all at once when
/// `content_length` says how many there will be), each chunk within
/// `limits.idle_timeout` of the previous one.
pub async fn read_raw<S, E>(
    mut stream: S,
    content_length: Option<u64>,
    limits: BodyLimits,
    reservation: &mut Reservation,
) -> Result<Bytes, IngestError>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    let limit = limits.max_body_bytes;
    let too_large = || IngestError::BodyTooLarge { limit };
    let expected = match content_length {
        Some(length) => {
            let length = usize::try_from(length).map_err(|_| too_large())?;
            if length > limit {
                return Err(too_large());
            }
            if let Err(err) = reservation.ensure(length).await {
                return Err(refuse(stream, err, limits, 0).await);
            }
            length
        }
        None => 0,
    };
    let mut body = BytesMut::with_capacity(expected);
    let deadline = tokio::time::Instant::now() + limits.read_timeout;
    loop {
        let wait = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(limits.idle_timeout);
        let next = tokio::time::timeout(wait, stream.next())
            .await
            .map_err(|_| IngestError::BodyStalled)?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|_| IngestError::BodyRead)?;
        let total = body.len() + chunk.len();
        if total > limit {
            return Err(too_large());
        }
        if let Err(err) = reservation.ensure(total).await {
            return Err(refuse(stream, err, limits, total).await);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// Refuses a body with `err` after `read` bytes of it. A body refused for
/// lack of room (429) is first read to its end and discarded, within the
/// body limit and [`DRAIN_DEADLINE`]: a client still sending would
/// otherwise see the connection close under it (a broken pipe) instead of
/// the 429 and its `Retry-After`. Nothing read is held.
async fn refuse<S, E>(
    mut stream: S,
    err: IngestError,
    limits: BodyLimits,
    read: usize,
) -> IngestError
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    if !matches!(err, IngestError::Overloaded) {
        return err;
    }
    let mut read = read;
    let drained = tokio::time::timeout(DRAIN_DEADLINE, async {
        while read <= limits.max_body_bytes {
            match tokio::time::timeout(limits.idle_timeout, stream.next()).await {
                Ok(Some(Ok(chunk))) => read = read.saturating_add(chunk.len()),
                _ => break,
            }
        }
    });
    let _ = drained.await;
    err
}

/// A stream of decoded chunks that fails once more than `limit` bytes
/// came out.
struct Limited<S> {
    inner: S,
    produced: usize,
    limit: usize,
}

impl<S> Stream for Limited<S>
where
    S: Stream<Item = std::io::Result<Bytes>> + Unpin,
{
    type Item = Result<Bytes, IngestError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.poll_next_unpin(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(_))) => Poll::Ready(Some(Err(IngestError::Unreadable(
                "corrupt compressed body",
            )))),
            Poll::Ready(Some(Ok(chunk))) => {
                self.produced = self.produced.saturating_add(chunk.len());
                if self.produced > self.limit {
                    Poll::Ready(Some(Err(IngestError::DecodedTooLarge {
                        limit: self.limit,
                    })))
                } else {
                    Poll::Ready(Some(Ok(chunk)))
                }
            }
        }
    }
}

/// The decoded body as a stream of chunks of at most 64 KiB, never more
/// than `limits.max_decoded_bytes` in total.
pub fn decode_stream(
    raw: Bytes,
    encoding: ContentEncoding,
    limits: BodyLimits,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, IngestError>> + Send>> {
    let reader = std::io::Cursor::new(raw);
    let chunks: Pin<Box<dyn Stream<Item = std::io::Result<Bytes>> + Send>> = match encoding {
        ContentEncoding::Identity => {
            Box::pin(ReaderStream::with_capacity(reader, DECODED_CHUNK_BYTES))
        }
        ContentEncoding::Gzip => {
            let mut decoder = GzipDecoder::new(reader);
            decoder.multiple_members(true);
            Box::pin(ReaderStream::with_capacity(decoder, DECODED_CHUNK_BYTES))
        }
        ContentEncoding::Zstd => {
            let mut decoder = ZstdDecoder::with_params(
                reader,
                &[async_compression::zstd::DParameter::window_log_max(
                    limits.zstd_window_log_max,
                )],
            );
            decoder.multiple_members(true);
            Box::pin(ReaderStream::with_capacity(decoder, DECODED_CHUNK_BYTES))
        }
    };
    Box::pin(Limited {
        inner: chunks,
        produced: 0,
        limit: limits.max_decoded_bytes,
    })
}

/// The whole decoded body (for the JSON endpoints), at most
/// `limits.max_decoded_bytes`, charged to `reservation` on top of `held`
/// bytes: once for the decoded bytes and once for what they decode into.
/// An uncompressed body is returned as is. A compressed one is decoded
/// twice: first only to measure it, so the request reserves what it needs
/// in one step instead of growing its reservation chunk by chunk while
/// holding it ([`crate::budget`]), then into a buffer of exactly that
/// size.
pub async fn decode_to_bytes(
    raw: Bytes,
    encoding: ContentEncoding,
    limits: BodyLimits,
    reservation: &mut Reservation,
    held: usize,
) -> Result<Bytes, IngestError> {
    if encoding == ContentEncoding::Identity {
        let limit = limits.max_decoded_bytes;
        if raw.len() > limit {
            return Err(IngestError::DecodedTooLarge { limit });
        }
        reservation.ensure(held.saturating_add(raw.len())).await?;
        return Ok(raw);
    }
    let mut size: usize = 0;
    let mut measure = decode_stream(raw.clone(), encoding, limits);
    while let Some(chunk) = measure.next().await {
        size = size.saturating_add(chunk?.len());
        tokio::task::coop::consume_budget().await;
    }
    reservation
        .ensure(held.saturating_add(size.saturating_mul(2)))
        .await?;
    let mut decoded = BytesMut::with_capacity(size);
    let mut chunks = decode_stream(raw, encoding, limits);
    while let Some(chunk) = chunks.next().await {
        decoded.extend_from_slice(&chunk?);
        tokio::task::coop::consume_budget().await;
    }
    Ok(decoded.freeze())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::time::Duration;

    use futures_util::stream;

    use super::*;
    use crate::budget::MemoryBudget;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zstd(data: &[u8]) -> Vec<u8> {
        zstd::bulk::compress(data, 3).unwrap()
    }

    async fn decode_all(
        raw: &[u8],
        encoding: ContentEncoding,
        limits: BodyLimits,
    ) -> Result<Vec<u8>, IngestError> {
        let budget = MemoryBudget::new(1 << 30, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        let decoded = decode_to_bytes(
            Bytes::copy_from_slice(raw),
            encoding,
            limits,
            &mut reservation,
            0,
        )
        .await?;
        assert!(reservation.reserved() >= decoded.len());
        Ok(decoded.to_vec())
    }

    async fn collect_stream(
        raw: Vec<u8>,
        encoding: ContentEncoding,
        limits: BodyLimits,
    ) -> Result<Vec<u8>, IngestError> {
        let mut decoded = decode_stream(Bytes::from(raw), encoding, limits);
        let mut out = Vec::new();
        while let Some(chunk) = decoded.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    #[test]
    fn encodings_parse_from_the_header() {
        assert_eq!(
            ContentEncoding::from_header(None).unwrap(),
            ContentEncoding::Identity
        );
        assert_eq!(
            ContentEncoding::from_header(Some(" ")).unwrap(),
            ContentEncoding::Identity
        );
        assert_eq!(
            ContentEncoding::from_header(Some("ZSTD")).unwrap(),
            ContentEncoding::Zstd
        );
        assert_eq!(
            ContentEncoding::from_header(Some("x-gzip")).unwrap(),
            ContentEncoding::Gzip
        );
        for bad in ["br", "gzip, zstd", "deflate"] {
            assert!(matches!(
                ContentEncoding::from_header(Some(bad)),
                Err(IngestError::UnsupportedEncoding)
            ));
        }
    }

    #[tokio::test]
    async fn raw_bodies_are_capped_and_reserved() {
        let budget = MemoryBudget::new(64 << 20, Duration::from_millis(10));
        let chunks = || {
            stream::iter(vec![
                Ok::<_, std::io::Error>(Bytes::from_static(b"abc")),
                Ok(Bytes::from_static(b"def")),
            ])
        };
        let limits = |max_body_bytes| BodyLimits {
            max_body_bytes,
            ..BodyLimits::default()
        };
        let mut reservation = budget.reservation();
        let body = read_raw(chunks(), None, limits(6), &mut reservation)
            .await
            .unwrap();
        assert_eq!(&body[..], b"abcdef");
        assert!(reservation.reserved() >= 6);
        let mut reservation = budget.reservation();
        assert!(matches!(
            read_raw(chunks(), None, limits(5), &mut reservation).await,
            Err(IngestError::BodyTooLarge { limit: 5 })
        ));
        // A declared length over the limit fails before reading.
        assert!(matches!(
            read_raw(chunks(), Some(100), limits(50), &mut reservation).await,
            Err(IngestError::BodyTooLarge { limit: 50 })
        ));
        let failing = stream::iter(vec![Err::<Bytes, _>(std::io::Error::other("reset"))]);
        assert!(matches!(
            read_raw(failing, None, limits(5), &mut reservation).await,
            Err(IngestError::BodyRead)
        ));
        // A body that stops arriving is abandoned.
        let stalled = stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from_static(b"a"))])
            .chain(stream::pending());
        let quick = BodyLimits {
            idle_timeout: Duration::from_millis(20),
            ..limits(5)
        };
        assert!(matches!(
            read_raw(Box::pin(stalled), None, quick, &mut reservation).await,
            Err(IngestError::BodyStalled)
        ));
        // So is one that trickles in within the idle timeout but takes
        // longer than the whole-body deadline.
        let trickle = stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            Some((Ok::<_, std::io::Error>(Bytes::from_static(b"a")), ()))
        });
        let slow = BodyLimits {
            idle_timeout: Duration::from_millis(50),
            read_timeout: Duration::from_millis(100),
            ..limits(1_000)
        };
        let started = std::time::Instant::now();
        assert!(matches!(
            read_raw(Box::pin(trickle), None, slow, &mut reservation).await,
            Err(IngestError::BodyStalled)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_body_refused_for_lack_of_room_is_read_to_its_end_first() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let budget = MemoryBudget::new(1 << 20, Duration::from_millis(10));
        let mut full = budget.reservation();
        full.ensure(1 << 20).await.unwrap();
        let polled = Arc::new(AtomicUsize::new(0));
        let chunks = || {
            let polled = Arc::clone(&polled);
            stream::iter((0..5).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![0_u8; 1_000]))))
                .inspect(move |_| {
                    polled.fetch_add(1, Ordering::Relaxed);
                })
        };
        for content_length in [None, Some(5_000)] {
            polled.store(0, Ordering::Relaxed);
            let mut reservation = budget.reservation();
            let result = read_raw(
                Box::pin(chunks()),
                content_length,
                BodyLimits::default(),
                &mut reservation,
            )
            .await;
            assert!(matches!(result, Err(IngestError::Overloaded)), "{result:?}");
            assert_eq!(polled.load(Ordering::Relaxed), 5, "{content_length:?}");
            assert_eq!(reservation.reserved(), 0);
        }
    }

    #[tokio::test]
    async fn compressed_bodies_are_reserved_in_one_step() {
        let data = vec![b'x'; 5 << 20];
        let budget = MemoryBudget::new(64 << 20, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        let decoded = decode_to_bytes(
            Bytes::from(zstd(&data)),
            ContentEncoding::Zstd,
            BodyLimits::default(),
            &mut reservation,
            0,
        )
        .await
        .unwrap();
        assert_eq!(decoded.len(), data.len());
        // Twice the decoded size, not more (the buffer had its exact
        // size from the start).
        assert!(reservation.reserved() >= 2 * data.len());
        assert!(reservation.reserved() < 2 * data.len() + (1 << 20));
    }

    #[tokio::test]
    async fn streams_decode_every_encoding() {
        let data: Vec<u8> = (0..300_000_u32)
            .flat_map(|i| (i % 251).to_le_bytes())
            .collect();
        let limits = BodyLimits::default();
        for (raw, encoding) in [
            (data.clone(), ContentEncoding::Identity),
            (gzip(&data), ContentEncoding::Gzip),
            (zstd(&data), ContentEncoding::Zstd),
        ] {
            assert_eq!(
                collect_stream(raw.clone(), encoding, limits).await.unwrap(),
                data
            );
            assert_eq!(decode_all(&raw, encoding, limits).await.unwrap(), data);
        }
        // Concatenated members and frames are one body.
        let mut members = gzip(b"ab");
        members.extend(gzip(b"cd"));
        assert_eq!(
            collect_stream(members.clone(), ContentEncoding::Gzip, limits)
                .await
                .unwrap(),
            b"abcd"
        );
        assert_eq!(
            decode_all(&members, ContentEncoding::Gzip, limits)
                .await
                .unwrap(),
            b"abcd"
        );
        let mut frames = zstd(b"ab");
        frames.extend(zstd(b"cd"));
        assert_eq!(
            collect_stream(frames.clone(), ContentEncoding::Zstd, limits)
                .await
                .unwrap(),
            b"abcd"
        );
        assert_eq!(
            decode_all(&frames, ContentEncoding::Zstd, limits)
                .await
                .unwrap(),
            b"abcd"
        );
    }

    #[tokio::test]
    async fn decompression_bombs_stop_at_the_limit() {
        let zeros = vec![0_u8; 8 << 20];
        let limits = BodyLimits {
            max_decoded_bytes: 1 << 20,
            ..BodyLimits::default()
        };
        for (raw, encoding) in [
            (gzip(&zeros), ContentEncoding::Gzip),
            (zstd(&zeros), ContentEncoding::Zstd),
            (zeros.clone(), ContentEncoding::Identity),
        ] {
            assert!(raw.len() <= zeros.len());
            assert!(matches!(
                collect_stream(raw.clone(), encoding, limits).await,
                Err(IngestError::DecodedTooLarge { limit }) if limit == 1 << 20
            ));
            assert!(matches!(
                decode_all(&raw, encoding, limits).await,
                Err(IngestError::DecodedTooLarge { .. })
            ));
        }
    }

    #[tokio::test]
    async fn corrupt_streams_and_large_windows_are_unreadable() {
        let limits = BodyLimits::default();
        for encoding in [ContentEncoding::Gzip, ContentEncoding::Zstd] {
            let garbage = b"definitely not compressed".to_vec();
            assert!(matches!(
                collect_stream(garbage.clone(), encoding, limits).await,
                Err(IngestError::Unreadable(_))
            ));
            assert!(matches!(
                decode_all(&garbage, encoding, limits).await,
                Err(IngestError::Unreadable(_))
            ));
        }
        // A frame compressed with a 32 MiB window.
        let data = vec![7_u8; 1 << 16];
        let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3).unwrap();
        encoder.window_log(25).unwrap();
        encoder.long_distance_matching(true).unwrap();
        encoder.write_all(&data).unwrap();
        let big_window = encoder.finish().unwrap();
        let small = BodyLimits {
            zstd_window_log_max: 20,
            ..limits
        };
        assert!(
            decode_all(&big_window, ContentEncoding::Zstd, small)
                .await
                .is_err()
        );
        assert!(
            collect_stream(big_window.clone(), ContentEncoding::Zstd, small)
                .await
                .is_err()
        );
        assert_eq!(
            decode_all(
                &big_window,
                ContentEncoding::Zstd,
                BodyLimits {
                    zstd_window_log_max: 25,
                    ..limits
                }
            )
            .await
            .unwrap(),
            data
        );
    }

    #[tokio::test]
    async fn decoded_chunks_are_at_most_64_kib() {
        let data = vec![b'x'; 200_000];
        for (raw, encoding) in [
            (data.clone(), ContentEncoding::Identity),
            (gzip(&data), ContentEncoding::Gzip),
            (zstd(&data), ContentEncoding::Zstd),
        ] {
            let mut sizes = Vec::new();
            let mut chunks = decode_stream(Bytes::from(raw), encoding, BodyLimits::default());
            while let Some(chunk) = chunks.next().await {
                sizes.push(chunk.unwrap().len());
            }
            assert_eq!(sizes.iter().sum::<usize>(), data.len(), "{encoding:?}");
            assert_eq!(sizes.iter().max(), Some(&(64 * 1024)), "{encoding:?}");
        }
    }

    #[test]
    fn identity_may_be_named() {
        for name in ["identity", "Identity", " IDENTITY "] {
            assert_eq!(
                ContentEncoding::from_header(Some(name)).unwrap(),
                ContentEncoding::Identity,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_declared_length_may_fill_the_limit() {
        let budget = MemoryBudget::new(1 << 20, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        let chunks = stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from_static(b"abcdef"))]);
        let limits = BodyLimits {
            max_body_bytes: 6,
            ..BodyLimits::default()
        };
        let body = read_raw(chunks, Some(6), limits, &mut reservation)
            .await
            .unwrap();
        assert_eq!(&body[..], b"abcdef");
    }

    #[tokio::test]
    async fn the_whole_body_deadline_runs_from_the_start_of_the_read() {
        // Chunks a few milliseconds apart, well within both timeouts.
        let paced = stream::unfold(0, |sent| async move {
            if sent == 3 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
            Some((Ok::<_, std::io::Error>(Bytes::from_static(b"ab")), sent + 1))
        });
        let budget = MemoryBudget::new(1 << 20, Duration::from_millis(10));
        let mut reservation = budget.reservation();
        let limits = BodyLimits {
            idle_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(10),
            ..BodyLimits::default()
        };
        let body = read_raw(Box::pin(paced), None, limits, &mut reservation)
            .await
            .unwrap();
        assert_eq!(&body[..], b"ababab");
    }

    #[tokio::test]
    async fn a_body_may_decode_to_exactly_its_limit() {
        let data = vec![b'x'; 1_000];
        let limits = |max_decoded_bytes| BodyLimits {
            max_decoded_bytes,
            ..BodyLimits::default()
        };
        for (raw, encoding) in [
            (gzip(&data), ContentEncoding::Gzip),
            (zstd(&data), ContentEncoding::Zstd),
            (data.clone(), ContentEncoding::Identity),
        ] {
            assert_eq!(
                collect_stream(raw.clone(), encoding, limits(1_000))
                    .await
                    .unwrap(),
                data,
                "{encoding:?}"
            );
            assert_eq!(
                decode_all(&raw, encoding, limits(1_000)).await.unwrap(),
                data,
                "{encoding:?}"
            );
            assert!(matches!(
                collect_stream(raw.clone(), encoding, limits(999)).await,
                Err(IngestError::DecodedTooLarge { limit: 999 })
            ));
            assert!(matches!(
                decode_all(&raw, encoding, limits(999)).await,
                Err(IngestError::DecodedTooLarge { limit: 999 })
            ));
        }
    }
}
