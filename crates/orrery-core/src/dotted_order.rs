//! LangSmith `dotted_order`.
//!
//! A segment is a run's start time formatted `%Y%m%dT%H%M%S%fZ` (UTC, six
//! fractional digits) immediately followed by the run id as a 36-character
//! UUID, for example
//! `20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de`. A run's
//! `dotted_order` is its parent's, a `.`, and its own segment; a root has
//! one segment. Lexicographic order of `dotted_order` is execution order
//! within a trace (`docs/contracts/langsmith-compat.md` section 4.3,
//! `docs/contracts/data-model.md` section 6).

use std::fmt;
use std::str::FromStr;

use chrono::{Datelike, NaiveDate, Timelike};
use uuid::Uuid;

use crate::error::{ErrorCode, HasErrorCode};
use crate::ids::{RunId, TraceId};
use crate::time::Timestamp;

/// Length of the timestamp part of a segment (`20261027T174424932410Z`).
const TIME_LEN: usize = 22;
/// Length of a segment: the timestamp and a hyphenated UUID.
pub const SEGMENT_LEN: usize = TIME_LEN + 36;

/// One segment: a run's start time and id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Segment {
    /// The run's start time (microseconds).
    pub start_time: Timestamp,
    /// The run's id.
    pub run_id: RunId,
}

/// A parsed `dotted_order`: the segments of a run's ancestors, root first,
/// and of the run itself, last.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DottedOrder {
    /// Every segment, root first; never empty.
    segments: Vec<Segment>,
    /// The last segment, kept apart so reading it cannot fail.
    own: Segment,
}

/// A `dotted_order` that does not parse or contradicts the run's ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DottedOrderError {
    /// The string is empty.
    #[error("dotted_order is empty")]
    Empty,
    /// A segment is not `%Y%m%dT%H%M%S%fZ<uuid>`.
    #[error("dotted_order segment {index} is malformed")]
    InvalidSegment {
        /// Zero-based index of the malformed segment.
        index: usize,
    },
    /// The last segment names another run than `id`.
    #[error("the last dotted_order segment does not name the run")]
    RunIdMismatch,
    /// The first segment names another run than `trace_id`.
    #[error("the first dotted_order segment does not name the trace")]
    TraceIdMismatch,
    /// The second-to-last segment names another run than `parent_run_id`.
    #[error("the second-to-last dotted_order segment does not name the parent run")]
    ParentRunIdMismatch,
}

impl HasErrorCode for DottedOrderError {
    fn error_code(&self) -> ErrorCode {
        ErrorCode::Unprocessable
    }
}

impl Segment {
    /// Parses one segment.
    fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != SEGMENT_LEN || !text.is_ascii() {
            return None;
        }
        if bytes.get(8) != Some(&b'T') || bytes.get(21) != Some(&b'Z') {
            return None;
        }
        let field = |range: std::ops::Range<usize>| bytes.get(range).and_then(digits);
        let year = field(0..4)?;
        let month = field(4..6)?;
        let day = field(6..8)?;
        let hour = field(9..11)?;
        let minute = field(11..13)?;
        let second = field(13..15)?;
        let micros = field(15..21)?;
        let date = NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)?;
        let datetime = date.and_hms_micro_opt(hour, minute, second, micros)?;
        let start_time = Timestamp::from_micros(datetime.and_utc().timestamp_micros());
        // The text is ASCII, so byte offsets are character boundaries.
        // A 36-character UUID parses only in the hyphenated form.
        let uuid = Uuid::try_parse(text.get(TIME_LEN..)?).ok()?;
        Some(Self {
            start_time,
            run_id: RunId::from_uuid(uuid),
        })
    }

    fn write(&self, out: &mut String) {
        use std::fmt::Write as _;
        let dt = self.start_time.to_datetime();
        // Writing to a String cannot fail.
        let _ = write!(
            out,
            "{:04}{:02}{:02}T{:02}{:02}{:02}{:06}Z{}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.timestamp_subsec_micros(),
            self.run_id
        );
    }
}

/// Parses ASCII digits into a number.
fn digits(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0_u32, |acc, b| {
        b.is_ascii_digit().then(|| acc * 10 + u32::from(b - b'0'))
    })
}

impl DottedOrder {
    /// Parses a `dotted_order`.
    pub fn parse(text: &str) -> Result<Self, DottedOrderError> {
        if text.is_empty() {
            return Err(DottedOrderError::Empty);
        }
        let segments = text
            .split('.')
            .enumerate()
            .map(|(index, segment)| {
                Segment::parse(segment).ok_or(DottedOrderError::InvalidSegment { index })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_segments(segments).ok_or(DottedOrderError::Empty)
    }

    /// The `dotted_order` of a root run.
    pub fn root(start_time: Timestamp, run_id: RunId) -> Self {
        let own = Segment { start_time, run_id };
        Self {
            segments: vec![own],
            own,
        }
    }

    /// The `dotted_order` of a child of the run with this `dotted_order`.
    #[must_use]
    pub fn child(&self, start_time: Timestamp, run_id: RunId) -> Self {
        let mut segments = Vec::with_capacity(self.segments.len() + 1);
        segments.extend_from_slice(&self.segments);
        let own = Segment { start_time, run_id };
        segments.push(own);
        Self { segments, own }
    }

    /// Builds a `dotted_order` from segments, root first. `None` when
    /// `segments` is empty.
    pub fn from_segments(segments: Vec<Segment>) -> Option<Self> {
        let own = *segments.last()?;
        Some(Self { segments, own })
    }

    /// The segments, root first.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// The segments of the run's ancestors, root first (every segment but
    /// the last).
    pub fn ancestors(&self) -> &[Segment] {
        self.segments
            .split_last()
            .map_or(&[], |(_, ancestors)| ancestors)
    }

    /// The run's own segment (the last).
    pub fn last(&self) -> Segment {
        self.own
    }

    /// The run this `dotted_order` belongs to.
    pub fn run_id(&self) -> RunId {
        self.last().run_id
    }

    /// The run's start time: the timestamp of the last segment, which
    /// orrery uses as the run's identity start time.
    pub fn start_time(&self) -> Timestamp {
        self.last().start_time
    }

    /// The trace: the run named by the first segment.
    pub fn trace_id(&self) -> TraceId {
        let root = self.segments.first().unwrap_or(&self.own);
        TraceId::from_uuid(root.run_id.as_uuid())
    }

    /// The parent run: the run named by the second-to-last segment.
    pub fn parent_run_id(&self) -> Option<RunId> {
        self.ancestors().last().map(|parent| parent.run_id)
    }

    /// The depth in the tree: the number of segments minus one.
    pub fn depth(&self) -> usize {
        self.ancestors().len()
    }

    /// Checks the consequences of the format against a run's ids
    /// (`docs/contracts/langsmith-compat.md` section 4.3): the last segment
    /// names `run_id`, the first names `trace_id` (if given), and with two
    /// or more segments the second-to-last names `parent_run_id` (if
    /// given).
    pub fn validate(
        &self,
        run_id: RunId,
        trace_id: Option<TraceId>,
        parent_run_id: Option<RunId>,
    ) -> Result<(), DottedOrderError> {
        if self.run_id() != run_id {
            return Err(DottedOrderError::RunIdMismatch);
        }
        if trace_id.is_some_and(|trace| trace != self.trace_id()) {
            return Err(DottedOrderError::TraceIdMismatch);
        }
        if let (Some(parent), Some(expected)) = (parent_run_id, self.parent_run_id())
            && parent != expected
        {
            return Err(DottedOrderError::ParentRunIdMismatch);
        }
        Ok(())
    }

    /// The canonical text.
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.segments.len() * (SEGMENT_LEN + 1));
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                out.push('.');
            }
            segment.write(&mut out);
        }
        out
    }
}

/// The text of one segment for `start_time` and `run_id`.
pub fn segment_text(start_time: Timestamp, run_id: RunId) -> String {
    let mut out = String::with_capacity(SEGMENT_LEN);
    Segment { start_time, run_id }.write(&mut out);
    out
}

impl fmt::Display for DottedOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

impl FromStr for DottedOrder {
    type Err = DottedOrderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const ROOT: &str = "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de";
    const CHILD: &str = "20261027T174424932511Z01a17e76-9c65-7000-8000-000000000002";

    #[test]
    fn parses_the_sdk_format() {
        let text = format!("{ROOT}.{CHILD}");
        let order = DottedOrder::parse(&text).unwrap();
        assert_eq!(order.segments().len(), 2);
        assert_eq!(order.depth(), 1);
        assert_eq!(
            order.trace_id().to_string(),
            "01a17e76-9c64-738e-9cc4-e33934b7a2de"
        );
        assert_eq!(
            order.run_id().to_string(),
            "01a17e76-9c65-7000-8000-000000000002"
        );
        assert_eq!(
            order.parent_run_id().unwrap().to_string(),
            "01a17e76-9c64-738e-9cc4-e33934b7a2de"
        );
        assert_eq!(
            order.start_time().to_string(),
            "2026-10-27T17:44:24.932511Z"
        );
        assert_eq!(order.to_string(), text);
        assert_eq!(DottedOrder::parse(ROOT).unwrap().parent_run_id(), None);
    }

    #[test]
    fn rejects_malformed_text() {
        assert_eq!(DottedOrder::parse(""), Err(DottedOrderError::Empty));
        let bad = [
            // Missing T / Z, bad digits, impossible dates, short uuid,
            // simple-form uuid, empty segment, non-ASCII.
            "20261027X174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "20261027T174424932410X01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "2026102aT174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "20261327T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "20261027T254424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de",
            "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2d",
            "20261027T174424932410Z01a17e769c64738e9cc4e33934b7a2de0000",
            "20261027T174424932410Zé1a17e76-9c64-738e-9cc4-e33934b7a2d",
        ];
        for text in bad {
            assert_eq!(
                DottedOrder::parse(text),
                Err(DottedOrderError::InvalidSegment { index: 0 }),
                "{text}"
            );
        }
        assert_eq!(
            DottedOrder::parse(&format!("{ROOT}.")),
            Err(DottedOrderError::InvalidSegment { index: 1 })
        );
        assert_eq!(
            DottedOrder::parse(&format!("{ROOT}..{CHILD}")),
            Err(DottedOrderError::InvalidSegment { index: 1 })
        );
    }

    #[test]
    fn validates_against_the_run_ids() {
        let order = DottedOrder::parse(&format!("{ROOT}.{CHILD}")).unwrap();
        let root: RunId = "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap();
        let child: RunId = "01a17e76-9c65-7000-8000-000000000002".parse().unwrap();
        let trace = TraceId::from_uuid(root.as_uuid());
        let other: RunId = "01a17e76-9c65-7000-8000-000000000009".parse().unwrap();

        assert_eq!(order.validate(child, Some(trace), Some(root)), Ok(()));
        assert_eq!(order.validate(child, None, None), Ok(()));
        assert_eq!(
            order.validate(other, Some(trace), Some(root)),
            Err(DottedOrderError::RunIdMismatch)
        );
        assert_eq!(
            order.validate(child, Some(TraceId::from_uuid(other.as_uuid())), None),
            Err(DottedOrderError::TraceIdMismatch)
        );
        assert_eq!(
            order.validate(child, Some(trace), Some(other)),
            Err(DottedOrderError::ParentRunIdMismatch)
        );
        // A root has no parent segment to contradict.
        let root_order = DottedOrder::parse(ROOT).unwrap();
        assert_eq!(root_order.validate(root, Some(trace), Some(other)), Ok(()));
    }

    #[test]
    fn builds_children() {
        let root: RunId = "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap();
        let child: RunId = "01a17e76-9c65-7000-8000-000000000002".parse().unwrap();
        let order = DottedOrder::root(
            Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap(),
            root,
        )
        .child(
            Timestamp::parse("2026-10-27T17:44:24.932511Z").unwrap(),
            child,
        );
        assert_eq!(order.to_string(), format!("{ROOT}.{CHILD}"));
        assert_eq!(segment_text(order.start_time(), order.run_id()), CHILD);
        assert!(DottedOrder::from_segments(Vec::new()).is_none());
    }

    fn segment() -> impl Strategy<Value = Segment> {
        (
            Timestamp::MIN.as_micros()..=Timestamp::MAX.as_micros(),
            any::<[u8; 16]>(),
        )
            .prop_map(|(micros, bytes)| Segment {
                start_time: Timestamp::from_micros(micros),
                run_id: RunId::from_bytes(bytes),
            })
    }

    proptest! {
        #[test]
        fn text_round_trips(segments in proptest::collection::vec(segment(), 1..8)) {
            let order = DottedOrder::from_segments(segments).unwrap();
            let text = order.to_string();
            prop_assert_eq!(text.len(), order.segments().len() * (SEGMENT_LEN + 1) - 1);
            let parsed = DottedOrder::parse(&text).unwrap();
            prop_assert_eq!(&parsed, &order);
            prop_assert_eq!(parsed.to_string(), text);
            prop_assert_eq!(parsed.depth(), order.segments().len() - 1);
        }

        #[test]
        fn text_order_is_start_time_order_for_siblings(a in segment(), b in segment()) {
            let parent = DottedOrder::root(Timestamp::from_micros(0), RunId::from_bytes([7; 16]));
            let first = parent.child(a.start_time, a.run_id).to_string();
            let second = parent.child(b.start_time, b.run_id).to_string();
            if a.start_time != b.start_time {
                prop_assert_eq!(first < second, a.start_time < b.start_time);
            }
        }

        #[test]
        fn arbitrary_text_never_panics(text in "\\PC{0,200}") {
            let _ = DottedOrder::parse(&text);
        }
    }

    #[test]
    fn a_segment_names_its_run_only_by_the_hyphenated_uuid() {
        // The UUID parser alone accepts these spellings, and a segment's
        // length is what rules them out (langsmith-compat.md section 4.3).
        for uuid in [
            "01a17e769c64738e9cc4e33934b7a2de",
            "{01a17e76-9c64-738e-9cc4-e33934b7a2de}",
            "urn:uuid:01a17e76-9c64-738e-9cc4-e33934b7a2de",
        ] {
            assert!(Uuid::try_parse(uuid).is_ok(), "{uuid}");
            assert_eq!(
                DottedOrder::parse(&format!("20261027T174424932410Z{uuid}")),
                Err(DottedOrderError::InvalidSegment { index: 0 }),
                "{uuid}"
            );
        }
    }
}
