//! B-2 bounded decoding and exhausted-budget refusal controls.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::io::Write as _;
use std::time::{Duration, Instant};

use bytes::Bytes;
use orrery_ingest::IngestError;
use orrery_ingest::body::{BodyLimits, ContentEncoding, decode_to_bytes};
use orrery_ingest::budget::MemoryBudget;

#[tokio::test]
async fn acceptance_full_budget_waits_then_refuses_without_leaking_reservations() {
    let budget = MemoryBudget::new(3 * 1024 * 1024, Duration::from_millis(40));
    let mut holder = budget.reservation();
    holder.ensure(budget.bytes()).await.unwrap();
    assert_eq!(budget.available(), 0);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let budget = budget.clone();
        tasks.spawn(async move {
            let mut waiting = budget.reservation();
            let started = Instant::now();
            let result = waiting.ensure(1).await;
            (result, started.elapsed())
        });
    }
    while let Some(result) = tasks.join_next().await {
        let (result, elapsed) = result.unwrap();
        assert!(matches!(result, Err(IngestError::Overloaded)));
        assert!(elapsed >= Duration::from_millis(40));
        assert!(elapsed < Duration::from_secs(2));
    }
    assert_eq!(budget.available(), 0);
    drop(holder);
    assert_eq!(budget.available(), budget.bytes());
    let mut recovered = budget.reservation();
    recovered.ensure(1).await.unwrap();
    assert!(budget.available() < budget.bytes());
    drop(recovered);
    assert_eq!(budget.available(), budget.bytes());
}

#[tokio::test]
async fn acceptance_zstd_window_accepts_eight_mib_and_refuses_next_representable_window() {
    let data = vec![7_u8; 65_536];
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3).unwrap();
    encoder.window_log(23).unwrap();
    encoder.long_distance_matching(true).unwrap();
    encoder.write_all(&data).unwrap();
    let mut frame = encoder.finish().unwrap();
    // Streaming frame: single-segment flag is unset; window descriptor is
    // 10 + (descriptor >> 3) exponent, with eighth-window mantissa steps.
    assert_eq!(&frame[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
    assert_eq!(frame[4] & 0x20, 0);
    assert_eq!(frame[5], 0x68); // 8 MiB
    let budget = MemoryBudget::new(16 * 1024 * 1024, Duration::from_secs(1));
    let mut reservation = budget.reservation();
    let restored = decode_to_bytes(
        Bytes::from(frame.clone()),
        ContentEncoding::Zstd,
        BodyLimits::default(),
        &mut reservation,
        0,
    )
    .await
    .unwrap();
    assert_eq!(restored, data);
    frame[5] = 0x69; // 9 MiB: the next representable window above 8 MiB.
    assert_eq!(zstd::decode_all(frame.as_slice()).unwrap(), data);
    let refused = decode_to_bytes(
        Bytes::from(frame),
        ContentEncoding::Zstd,
        BodyLimits::default(),
        &mut reservation,
        0,
    )
    .await;
    assert!(matches!(refused, Err(IngestError::Unreadable(_))));
    drop(reservation);
    assert_eq!(budget.available(), budget.bytes());
}

#[test]
fn acceptance_json_nesting_accepts_one_thousand_and_refuses_one_more() {
    for depth in [999, 1000, 1001] {
        let raw = format!("{}42{}", "[".repeat(depth), "]".repeat(depth));
        let parsed = orrery_ingest::json::parse(raw.as_bytes());
        if depth <= 1000 {
            let mut value = parsed.unwrap();
            for _ in 0..depth {
                value = value.as_array_mut().unwrap().pop().unwrap();
            }
            assert_eq!(value, 42);
        } else {
            assert!(matches!(
                parsed,
                Err(orrery_ingest::json::JsonError::TooDeep)
            ));
        }
    }
}
