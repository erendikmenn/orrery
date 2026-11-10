//! F-04: `Content-Encoding` decoding within its limits.
//!
//! The first byte picks the mode. Raw modes feed the input to a decoder as
//! a body; the compressing modes compress the input first, so that byte
//! mutations reach the limits, not only the decoders' header checks.

use std::io::Write as _;
use std::time::Duration;

use arbitrary::Unstructured;
use bytes::Bytes;
use futures_util::{StreamExt as _, stream};
use orrery_ingest::IngestError;
use orrery_ingest::body::{BodyLimits, ContentEncoding, decode_stream, decode_to_bytes, read_raw};
use orrery_ingest::budget::MemoryBudget;

/// Small limits keep a bomb's cost per execution low; the checks are the
/// same as at 256 MiB.
const MAX_DECODED: usize = 256 * 1024;
const MAX_BODY: usize = 1024 * 1024;
const ZSTD_WINDOW_LOG_MAX: u32 = 23;

fn limits() -> BodyLimits {
    BodyLimits {
        max_body_bytes: MAX_BODY,
        max_decoded_bytes: MAX_DECODED,
        zstd_window_log_max: ZSTD_WINDOW_LOG_MAX,
        ..BodyLimits::default()
    }
}

/// The window a zstd frame at the start of `bytes` asks for, read from its
/// header by the format's own rules (RFC 8878 3.1.1.1); `None` when it is
/// not such a frame.
fn zstd_window(bytes: &[u8]) -> Option<u64> {
    let header = bytes.strip_prefix(&[0x28, 0xB5, 0x2F, 0xFD])?;
    let descriptor = *header.first()?;
    let single_segment = descriptor & 0x20 != 0;
    let dictionary_bytes = [0, 1, 2, 4][usize::from(descriptor & 3)];
    if !single_segment {
        let window = *header.get(1)?;
        let exponent = u32::from(window >> 3);
        let mantissa = u64::from(window & 7);
        let base = 1_u64 << (10 + exponent);
        return Some(base + (base / 8) * mantissa);
    }
    let content_size_bytes = [1, 2, 4, 8][usize::from(descriptor >> 6)];
    let at = 1 + dictionary_bytes;
    let size = header.get(at..at + content_size_bytes)?;
    let mut value = [0_u8; 8];
    value[..content_size_bytes].copy_from_slice(size);
    let size = u64::from_le_bytes(value);
    Some(if content_size_bytes == 2 { size + 256 } else { size })
}

async fn decode_both(raw: Bytes, encoding: ContentEncoding) -> Result<Bytes, IngestError> {
    let limits = limits();
    let budget = MemoryBudget::new(64 * 1024 * 1024, Duration::ZERO);
    let mut reservation = budget.reservation();

    // The stream hands out what `decode_to_bytes` returns, in order.
    let mut chunks = decode_stream(raw.clone(), encoding, limits);
    let mut streamed = Vec::new();
    let mut failed = false;
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Ok(chunk) => streamed.extend_from_slice(&chunk),
            Err(_) => {
                failed = true;
                break;
            }
        }
        assert!(streamed.len() <= MAX_DECODED, "past max_decoded_bytes");
    }

    let held = raw.len();
    let decoded = decode_to_bytes(raw, encoding, limits, &mut reservation, held).await;
    match &decoded {
        Ok(decoded) => {
            assert!(decoded.len() <= MAX_DECODED, "past max_decoded_bytes");
            assert!(!failed, "the stream failed where the whole decode did not");
            assert_eq!(decoded.as_ref(), streamed.as_slice());
            // Both copies are charged for a compressed body.
            if encoding != ContentEncoding::Identity {
                assert!(reservation.reserved() >= held + decoded.len() * 2);
            }
        }
        Err(_) => assert!(failed || encoding == ContentEncoding::Identity),
    }
    decoded
}

/// What a round trip of `original` owes: the same bytes, or past the limit,
/// the refusal. AFL++ writes inputs of up to 1 MiB, over `MAX_DECODED`.
fn round_tripped(decoded: Result<Bytes, IngestError>, original: &[u8]) {
    if original.len() > MAX_DECODED {
        assert!(matches!(decoded, Err(IngestError::DecodedTooLarge { .. })));
    } else {
        assert_eq!(decoded.unwrap().as_ref(), original);
    }
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn zstd_with_window(data: &[u8], window_log: u32) -> Vec<u8> {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
    encoder.window_log(window_log).unwrap();
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

async fn check(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let mode = u.arbitrary::<u8>().unwrap_or(0) % 8;
    let rest = u.take_rest();
    match mode {
        // Raw bodies.
        0 => {
            let decoded = decode_both(Bytes::copy_from_slice(rest), ContentEncoding::Identity).await;
            round_tripped(decoded, rest);
        }
        1 => {
            let _ = decode_both(Bytes::copy_from_slice(rest), ContentEncoding::Gzip).await;
        }
        2 => {
            let window = zstd_window(rest);
            let decoded = decode_both(Bytes::copy_from_slice(rest), ContentEncoding::Zstd).await;
            if window.is_some_and(|window| window > 1 << ZSTD_WINDOW_LOG_MAX) {
                assert!(decoded.is_err(), "a zstd window past 8 MiB was accepted");
            }
        }
        // Round trips.
        3 => {
            let body = Bytes::from(gzip(rest));
            round_tripped(decode_both(body, ContentEncoding::Gzip).await, rest);
        }
        4 => {
            let body = Bytes::from(orrery_ingest::testing::zstd(rest));
            round_tripped(decode_both(body, ContentEncoding::Zstd).await, rest);
        }
        // A frame that declares a window past the limit is refused,
        // whatever it holds.
        5 => {
            // An empty stream is written as a frame of known size 0, whose
            // window is that size: give it a byte.
            let data = [rest, b"x"].concat();
            let body = Bytes::from(zstd_with_window(&data, ZSTD_WINDOW_LOG_MAX + 1));
            assert!(zstd_window(&body).is_some_and(|w| w > 1 << ZSTD_WINDOW_LOG_MAX));
            assert!(decode_both(body, ContentEncoding::Zstd).await.is_err());
        }
        // Bombs: both codecs refuse past the limit, however small the body.
        6 => {
            let filler = vec![rest.first().copied().unwrap_or(0); MAX_DECODED + 1];
            let body = Bytes::from(gzip(&filler));
            let outcome = decode_both(body, ContentEncoding::Gzip).await;
            assert!(matches!(outcome, Err(IngestError::DecodedTooLarge { .. })));
            let body = Bytes::from(orrery_ingest::testing::zstd(&filler));
            let outcome = decode_both(body, ContentEncoding::Zstd).await;
            assert!(matches!(outcome, Err(IngestError::DecodedTooLarge { .. })));
        }
        // Reading a chunked body: the raw limit, whatever the chunks.
        _ => {
            let budget = MemoryBudget::new(64 * 1024 * 1024, Duration::ZERO);
            let mut reservation = budget.reservation();
            let size = rest.first().map_or(1, |b| usize::from(*b) + 1);
            let chunks: Vec<Result<Bytes, std::io::Error>> = rest
                .chunks(size)
                .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
                .collect();
            let limits = BodyLimits {
                max_body_bytes: rest.len() / 2 + 1,
                ..limits()
            };
            let read = read_raw(stream::iter(chunks), None, limits, &mut reservation).await;
            match read {
                Ok(body) => {
                    assert_eq!(body.as_ref(), rest);
                    assert!(body.len() <= limits.max_body_bytes);
                    assert!(reservation.reserved() >= body.len());
                }
                Err(err) => {
                    assert!(matches!(err, IngestError::BodyTooLarge { .. }));
                    assert!(rest.len() > limits.max_body_bytes);
                }
            }
        }
    }
}

pub fn run(data: &[u8]) {
    crate::block_on(check(data));
}

#[cfg(test)]
mod tests {
    use super::{MAX_DECODED, run};

    /// A body one byte past the limit is the product's refusal, in each
    /// round trip mode, not a crash of the target.
    #[test]
    fn round_trips_past_the_limit_are_refused() {
        for mode in [0, 3, 4] {
            let mut input = vec![b'x'; MAX_DECODED + 2];
            input[0] = mode;
            run(&input);
        }
    }
}
