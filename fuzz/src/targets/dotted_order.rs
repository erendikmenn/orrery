//! F-09: `dotted_order` parsing, the canonical text, and the ids it implies.

use arbitrary::Unstructured;
use orrery_core::dotted_order::{DottedOrder, Segment};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::time::Timestamp;

fn check(text: &str) {
    let Ok(order) = DottedOrder::parse(text) else {
        return;
    };
    // The canonical text is the input, UUIDs in lowercase.
    let canonical = order.to_text();
    assert!(canonical.eq_ignore_ascii_case(text), "{canonical} / {text}");
    assert_eq!(DottedOrder::parse(&canonical).as_ref(), Ok(&order));
    assert_eq!(order.to_string(), canonical);

    let segments = order.segments();
    assert_eq!(segments.len(), text.split('.').count());
    assert_eq!(order.depth() + 1, segments.len());
    assert_eq!(order.last(), *segments.last().unwrap());
    assert_eq!(order.run_id(), order.last().run_id);
    assert_eq!(order.start_time(), order.last().start_time);
    assert_eq!(order.ancestors(), &segments[..segments.len() - 1]);
    assert_eq!(
        order.trace_id(),
        TraceId::from_uuid(segments[0].run_id.as_uuid())
    );
    assert_eq!(
        order.parent_run_id(),
        segments.len().checked_sub(2).map(|i| segments[i].run_id)
    );
    assert_eq!(
        DottedOrder::from_segments(segments.to_vec()).as_ref(),
        Some(&order)
    );

    // Consistency with ids: its own ids pass, any other run does not.
    let run = order.run_id();
    let parent = order.parent_run_id();
    order.validate(run, Some(order.trace_id()), parent).unwrap();
    order.validate(run, None, None).unwrap();
    let other = RunId::from_uuid(uuid::Uuid::from_u128(run.as_uuid().as_u128() ^ 1));
    assert!(order.validate(other, None, None).is_err());
    let other_trace = TraceId::from_uuid(uuid::Uuid::from_u128(order.trace_id().as_uuid().as_u128() ^ 1));
    assert!(order.validate(run, Some(other_trace), None).is_err());
    if let Some(parent) = parent {
        let wrong = RunId::from_uuid(uuid::Uuid::from_u128(parent.as_uuid().as_u128() ^ 1));
        assert!(order.validate(run, None, Some(wrong)).is_err());
    }

    let child = order.child(order.start_time(), other);
    assert_eq!(child.parent_run_id(), Some(run));
    assert_eq!(child.trace_id(), order.trace_id());
    assert_eq!(DottedOrder::parse(&child.to_text()).as_ref(), Ok(&child));
}

/// Well-formed orders from raw ids and times, mutated by one byte: the
/// format's fixed offsets are out of reach of byte mutations alone.
fn structured(data: &[u8]) -> Option<()> {
    let mut u = Unstructured::new(data);
    let mut segments = Vec::new();
    for _ in 0..u.int_in_range(1..=4_u8).ok()? {
        let micros: i64 = u.int_in_range(Timestamp::MIN.as_micros()..=Timestamp::MAX.as_micros()).ok()?;
        let bytes: [u8; 16] = u.arbitrary().ok()?;
        segments.push(Segment {
            start_time: Timestamp::from_micros(micros),
            run_id: RunId::from_uuid(uuid::Uuid::from_bytes(bytes)),
        });
    }
    let order = DottedOrder::from_segments(segments)?;
    let mut text = order.to_text().into_bytes();
    check(std::str::from_utf8(&text).ok()?);
    let at = u.arbitrary::<u16>().ok()? as usize % text.len();
    text[at] = u.arbitrary().ok()?;
    if let Ok(text) = std::str::from_utf8(&text) {
        check(text);
    }
    Some(())
}

pub fn run(data: &[u8]) {
    check(&String::from_utf8_lossy(data));
    structured(data);
}
