//! F-03: lenient JSON against `serde_json`.

use orrery_core::json::{MAX_DEPTH, NumberPolicy, ParseError, nesting_depth};
use orrery_ingest::json::{canonical, parse, repair};
use serde_json::Value;

/// `serde_json`'s own parser refuses nesting past this.
const SERDE_DEPTH: usize = 128;

/// The `\uXXXX` code units of a repaired text: none may be unpaired.
fn assert_no_lone_surrogates(text: &str) {
    let bytes = text.as_bytes();
    let unit_at = |at: usize| -> Option<u16> {
        let digits = bytes.get(at + 2..at + 6)?;
        (bytes.get(at) == Some(&b'\\') && bytes.get(at + 1) == Some(&b'u'))
            .then(|| u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok())?
    };
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        match unit_at(at) {
            Some(0xD800..=0xDBFF) => {
                let low = unit_at(at + 6);
                assert!(matches!(low, Some(0xDC00..=0xDFFF)), "{text:?}");
                at += 12;
            }
            Some(0xDC00..=0xDFFF) => panic!("a lone low surrogate in {text:?}"),
            _ => at += 2,
        }
    }
}

/// Whether two values are the same. orrery keeps a number's source token
/// (ADR 0024) where `serde_json` respells its exponent (`2.5e3` as
/// `2.5e+3`): the digits and the exponent must agree, not their spelling.
fn same(ours: &Value, reference: &Value) -> bool {
    let spelled = |n: &serde_json::Number| n.as_str().to_ascii_lowercase().replace("e+", "e");
    match (ours, reference) {
        (Value::Number(a), Value::Number(b)) => spelled(a) == spelled(b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (a, b) => a == b,
    }
}

fn within_depth(value: &Value, depth: usize) {
    assert!(depth <= MAX_DEPTH + 1);
    match value {
        Value::Array(items) => items.iter().for_each(|v| within_depth(v, depth + 1)),
        Value::Object(map) => map.values().for_each(|v| within_depth(v, depth + 1)),
        _ => {}
    }
}

pub fn run(data: &[u8]) {
    let repaired = repair(data);
    let depth = nesting_depth(repaired.as_bytes());
    let ours = parse(data);

    assert_no_lone_surrogates(&repaired);
    if depth > MAX_DEPTH {
        assert!(matches!(ours, Err(ParseError::TooDeep)));
        return;
    }
    // What the repair leaves, serde_json reads the same way. Its recursion
    // limit is the only input class left out.
    if depth < SERDE_DEPTH {
        let reference = serde_json::from_str::<Value>(&repaired);
        match (&ours, &reference) {
            (Ok(ours), Ok(reference)) => {
                assert!(same(ours, reference), "{ours:?} / {reference:?}: {repaired:?}");
            }
            (Err(_), Err(_)) => {}
            _ => panic!("{ours:?} / {reference:?} for {repaired:?}"),
        }
    }
    // Input serde_json accepts as it stands needs no repair at all.
    if let Ok(text) = std::str::from_utf8(data)
        && !text.starts_with('\u{FEFF}')
        && depth < SERDE_DEPTH
        && let Ok(strict) = serde_json::from_str::<Value>(text)
    {
        assert!(ours.as_ref().is_ok_and(|ours| same(ours, &strict)), "{text:?}");
    }
    let Ok(value) = ours else {
        return;
    };
    within_depth(&value, 0);
    // The canonical text is a fixed point, and a valid JSON text.
    let text = canonical(&value);
    let again = parse(text.as_bytes()).expect("canonical text parses");
    assert_eq!(again, value);
    assert_eq!(canonical(&again), text);
    // Other readers of the same text.
    assert_eq!(orrery_core::json::parse(&repaired).ok().as_ref(), Some(&value));
    // What the legacy reading holds, binary64 holds. A value a repeated key
    // replaced can fail it alone, so the converse does not hold.
    let legacy = orrery_core::json::parse_with(&repaired, NumberPolicy::Legacy);
    if legacy.is_ok() {
        assert!(orrery_core::json::binary64_numbers(value).is_some(), "{repaired:?}");
    }
}
