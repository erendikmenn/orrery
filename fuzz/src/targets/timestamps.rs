//! F-23: RFC 3339 and JS epoch milliseconds, within microsecond precision.

use arbitrary::Unstructured;
use orrery_core::time::Timestamp;
use orrery_ingest::langsmith::op::timestamp;
use serde_json::Value;

fn text(text: &str) {
    let Ok(time) = Timestamp::parse(text) else {
        return;
    };
    assert!(time.is_storable(), "{text}");
    let again = time.to_rfc3339();
    assert_eq!(Timestamp::parse(&again), Ok(time), "{text} -> {again}");
    assert_eq!(text.trim().parse::<Timestamp>(), Ok(time));
    // A wire string means the same on both paths.
    assert_eq!(timestamp(&Value::String(text.to_owned())), Some(time));
}

fn micros(micros: i64) {
    let time = Timestamp::from_micros(micros);
    assert_eq!(time.as_micros(), micros);
    let _ = time.to_datetime();
    if time.is_storable() {
        let text = time.to_rfc3339();
        assert_eq!(Timestamp::parse(&text), Ok(time), "{text}");
        let json = serde_json::to_value(time).unwrap();
        assert_eq!(serde_json::from_value::<Timestamp>(json).unwrap(), time);
    }
}

fn millis(millis: i64) {
    match Timestamp::from_millis(millis) {
        Some(time) => assert_eq!(time.as_micros(), millis * 1_000),
        None => assert!(millis.checked_mul(1_000).is_none()),
    }
    // A JS epoch number on the wire: storable times only, exact.
    let wire: Value = serde_json::from_str(&millis.to_string()).unwrap();
    if let Some(time) = timestamp(&wire) {
        assert!(time.is_storable());
        assert_eq!(time.as_micros(), millis * 1_000);
    }
}

fn wire(value: &Value) {
    if let Some(time) = timestamp(value) {
        assert!(time.is_storable(), "{value}");
        assert_eq!(Timestamp::parse(&time.to_rfc3339()), Ok(time));
    }
}

pub fn run(data: &[u8]) {
    text(&String::from_utf8_lossy(data));
    if let Ok(value) = orrery_ingest::json::parse(data) {
        wire(&value);
    }
    let mut u = Unstructured::new(data);
    if let Ok((a, b, nanos)) = u.arbitrary::<(i64, i64, u64)>() {
        micros(a);
        millis(b);
        let time = Timestamp::from_unix_nanos(nanos);
        assert!(time.as_micros() >= 0);
        micros(time.as_micros());
        let moved = Timestamp::from_micros(a).saturating_add_micros(b);
        assert_eq!(moved.as_micros(), a.saturating_add(b));
    }
}
