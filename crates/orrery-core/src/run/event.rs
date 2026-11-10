//! Run events (`docs/contracts/data-model.md` sections 3.1, 4.1 and 5).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{EventId, ExampleId, ProjectId, RequestId, RunId, TraceId, WorkspaceId};
use crate::run::payload::{Payload, PayloadField, truncate_utf8};
use crate::run::run_type::RunType;
use crate::time::Timestamp;
use crate::usage::{CostUsage, TokenUsage};

/// The immutable identity of a run, carried by every event.
///
/// `start_time` and `project_id` are part of the run's storage key, so all
/// events of a run agree on them; events with conflicting identity form
/// separate runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RunIdentity {
    /// The tenant.
    pub workspace_id: WorkspaceId,
    /// The project the run belongs to.
    pub project_id: ProjectId,
    /// The trace the run belongs to.
    pub trace_id: TraceId,
    /// The run.
    pub run_id: RunId,
    /// The run's start time: the last `dotted_order` segment's timestamp,
    /// else the `start_time` field, else the OTLP span start.
    pub start_time: Timestamp,
}

/// The kind of a run event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum EventKind {
    /// A create (LangSmith `post`), also when it carries `end_time`.
    Start = 1,
    /// An update that does not set `end_time`.
    Update = 2,
    /// An update that sets `end_time`; every OTLP span.
    End = 3,
    /// A liveness signal of a long-running run, optionally with a
    /// provisional snapshot. Reserved.
    Heartbeat = 4,
}

impl EventKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [Self::Start, Self::Update, Self::End, Self::Heartbeat];

    /// The phase component of the merge key: start 1 < update 2 < end 3
    /// (heartbeat 4, compared only among heartbeats).
    pub const fn phase(self) -> u8 {
        self as u8
    }

    /// The precedence component of the merge key: 0 for heartbeats, whose
    /// snapshots are provisional, 1 for every other kind.
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Heartbeat => 0,
            Self::Start | Self::Update | Self::End => 1,
        }
    }

    /// The name used in storage and logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Update => "update",
            Self::End => "end",
            Self::Heartbeat => "heartbeat",
        }
    }

    /// The kind with the given storage code, if any.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Start),
            2 => Some(Self::Update),
            3 => Some(Self::End),
            4 => Some(Self::Heartbeat),
            _ => None,
        }
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EventKind {
    type Err = UnknownName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or(UnknownName)
    }
}

/// The protocol an event arrived through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum EventSource {
    /// The LangSmith-compatible API.
    Langsmith = 1,
    /// OTLP over HTTP or gRPC.
    Otlp = 2,
    /// orrery's own API.
    Orrery = 3,
}

impl EventSource {
    /// The storage code.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The source with the given storage code, if any.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Langsmith),
            2 => Some(Self::Otlp),
            3 => Some(Self::Orrery),
            _ => None,
        }
    }
}

/// A name that is not one of the known values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown name")]
pub struct UnknownName;

/// How far ahead of the server a producer's clock may be: producer times
/// used for ordering are clamped to `received_at + 5 minutes`.
pub const MAX_CLOCK_SKEW_MICROS: i64 = 5 * 60 * 1_000_000;

/// The `event_time` of an event (`docs/contracts/data-model.md` section
/// 5.2): the producer's time for the change it describes, clamped against
/// clock skew, and never before the run's start for an event other than a
/// start.
///
/// - a heartbeat: its producer time (`heartbeat_time`, else `received_at`);
/// - an event that sets `end_time`: that end time;
/// - a start without `end_time`: the run's `start_time`;
/// - an update without `end_time`: `received_at`.
///
/// Only the ordering key is clamped; stored field values are never altered.
pub fn event_time(
    kind: EventKind,
    start_time: Timestamp,
    end_time: Option<Timestamp>,
    heartbeat_time: Option<Timestamp>,
    received_at: Timestamp,
) -> Timestamp {
    let latest = received_at.saturating_add_micros(MAX_CLOCK_SKEW_MICROS);
    let clamp = |producer_time: Timestamp| producer_time.min(latest);
    let time = match (kind, end_time) {
        (EventKind::Heartbeat, _) => heartbeat_time.map_or(received_at, clamp),
        (_, Some(end_time)) => clamp(end_time),
        (EventKind::Start, None) => clamp(start_time),
        (EventKind::Update | EventKind::End, None) => received_at,
    };
    if kind == EventKind::Start {
        time
    } else {
        time.max(clamp(start_time))
    }
}

/// Maximum size of one value of the flattened metadata index.
pub const METADATA_VALUE_MAX_BYTES: usize = 1_024;

/// The flattened metadata index of a run (`docs/contracts/data-model.md`
/// section 4.1): the top-level keys of `extra.metadata`, string values raw,
/// other values as compact JSON, each value cut to 1 KiB on a character
/// boundary. It serves filters; the exact metadata stays in `extra`.
pub fn metadata_index(metadata: &serde_json::Map<String, Value>) -> BTreeMap<String, String> {
    metadata
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => truncate_utf8(text, METADATA_VALUE_MAX_BYTES).to_owned(),
                other => {
                    let json = other.to_string();
                    truncate_utf8(&json, METADATA_VALUE_MAX_BYTES).to_owned()
                }
            };
            (key.clone(), text)
        })
        .collect()
}

/// The run fields an event provides. `None` means "not provided": it never
/// overwrites a value from another event. Empty values (`Some("")`,
/// `Some(vec![])`) are values and do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunFields {
    /// Display name.
    pub name: Option<String>,
    /// Run type.
    pub run_type: Option<RunType>,
    /// The parent run; `None` for roots and when not provided.
    pub parent_run_id: Option<RunId>,
    /// LangSmith `dotted_order` as sent (validated at ingest).
    pub dotted_order: Option<String>,
    /// End time.
    pub end_time: Option<Timestamp>,
    /// Time of the first streamed token.
    pub first_token_time: Option<Timestamp>,
    /// The dataset example of an experiment run.
    pub reference_example_id: Option<ExampleId>,
    /// The thread (conversation) the run belongs to.
    pub thread_id: Option<String>,
    /// Model name.
    pub model: Option<String>,
    /// Model provider.
    pub provider: Option<String>,
    /// Tags, replaced as a whole.
    pub tags: Option<Vec<String>>,
    /// The flattened metadata index ([`metadata_index`]), replaced as a
    /// whole.
    pub metadata: Option<BTreeMap<String, String>>,
    /// Inputs (canonical JSON object).
    pub inputs: Option<Payload>,
    /// Outputs (canonical JSON object).
    pub outputs: Option<Payload>,
    /// Error (canonical JSON string).
    pub error: Option<Payload>,
    /// Events (canonical JSON array).
    pub events: Option<Payload>,
    /// LangSmith `extra` (canonical JSON object).
    pub extra: Option<Payload>,
    /// LangSmith `serialized` (canonical JSON object).
    pub serialized: Option<Payload>,
    /// Token counts; each count merges on its own.
    #[serde(flatten)]
    pub tokens: TokenUsage,
    /// Costs; each cost merges on its own.
    #[serde(flatten)]
    pub cost: CostUsage,
    /// Token and cost details (JSON object text).
    pub usage_details: Option<String>,
    /// Raw OpenTelemetry attributes (JSON object text).
    pub attributes: Option<String>,
    /// OpenTelemetry span links (JSON array text).
    pub links: Option<String>,
}

impl RunFields {
    /// The stored form of a payload field.
    pub fn payload(&self, field: PayloadField) -> Option<&Payload> {
        match field {
            PayloadField::Inputs => self.inputs.as_ref(),
            PayloadField::Outputs => self.outputs.as_ref(),
            PayloadField::Error => self.error.as_ref(),
            PayloadField::Events => self.events.as_ref(),
            PayloadField::Extra => self.extra.as_ref(),
            PayloadField::Serialized => self.serialized.as_ref(),
        }
    }

    /// Mutable access to a payload field.
    pub fn payload_mut(&mut self, field: PayloadField) -> &mut Option<Payload> {
        match field {
            PayloadField::Inputs => &mut self.inputs,
            PayloadField::Outputs => &mut self.outputs,
            PayloadField::Error => &mut self.error,
            PayloadField::Events => &mut self.events,
            PayloadField::Extra => &mut self.extra,
            PayloadField::Serialized => &mut self.serialized,
        }
    }
}

/// One immutable run event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunEvent {
    /// The run this event belongs to.
    pub identity: RunIdentity,
    /// Deterministic id ([`EventId::derive`]).
    pub event_id: EventId,
    /// Server-assigned sequence number ([`crate::seq::SeqClock`]).
    pub seq: u64,
    /// The kind of change.
    pub kind: EventKind,
    /// The ordering time ([`event_time`]).
    pub event_time: Timestamp,
    /// When the server received the event.
    pub received_at: Timestamp,
    /// The protocol it arrived through.
    pub source: EventSource,
    /// The ingest request that carried it.
    pub request_id: RequestId,
    /// The fields it provides.
    pub fields: RunFields,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn t(micros: i64) -> Timestamp {
        Timestamp::from_micros(micros)
    }

    const MINUTE: i64 = 60_000_000;

    #[test]
    fn kinds_order_by_phase_and_precedence() {
        assert!(EventKind::Start.phase() < EventKind::Update.phase());
        assert!(EventKind::Update.phase() < EventKind::End.phase());
        assert_eq!(EventKind::Heartbeat.precedence(), 0);
        assert_eq!(EventKind::End.precedence(), 1);
        for kind in EventKind::ALL {
            assert_eq!(kind.as_str().parse::<EventKind>(), Ok(kind));
            assert_eq!(EventKind::from_code(kind.phase()), Some(kind));
        }
        assert_eq!("stop".parse::<EventKind>(), Err(UnknownName));
        assert_eq!(EventKind::from_code(0), None);
        assert_eq!(EventSource::from_code(2), Some(EventSource::Otlp));
        assert_eq!(EventSource::from_code(9), None);
        assert_eq!(EventSource::Orrery.code(), 3);
    }

    #[test]
    fn event_time_uses_the_producer_time_of_the_change() {
        let start = t(100 * MINUTE);
        let received = t(200 * MINUTE);
        // A create without end_time: the start time.
        assert_eq!(
            event_time(EventKind::Start, start, None, None, received),
            start
        );
        // A create or an end with end_time: the end time.
        let end = t(150 * MINUTE);
        assert_eq!(
            event_time(EventKind::Start, start, Some(end), None, received),
            end
        );
        assert_eq!(
            event_time(EventKind::End, start, Some(end), None, received),
            end
        );
        // An update without end_time: the receive time.
        assert_eq!(
            event_time(EventKind::Update, start, None, None, received),
            received
        );
        // A heartbeat: its own time, else the receive time.
        let beat = t(190 * MINUTE);
        assert_eq!(
            event_time(EventKind::Heartbeat, start, None, Some(beat), received),
            beat
        );
        assert_eq!(
            event_time(EventKind::Heartbeat, start, Some(end), None, received),
            received
        );
    }

    #[test]
    fn non_start_events_are_never_ordered_before_the_start() {
        // A JS run that ends within its start millisecond: end_time is
        // whole milliseconds, start_time has a microsecond counter.
        let start = t(1_000_500);
        let end = t(1_000_000);
        let received = t(2_000_000);
        assert_eq!(
            event_time(EventKind::End, start, Some(end), None, received),
            start
        );
        // A start keeps an end_time before its start time as is.
        assert_eq!(
            event_time(EventKind::Start, start, Some(end), None, received),
            end
        );
        let early_beat = t(10);
        assert_eq!(
            event_time(
                EventKind::Heartbeat,
                start,
                None,
                Some(early_beat),
                received
            ),
            start
        );
    }

    #[test]
    fn producer_clocks_ahead_are_clamped() {
        let received = t(100 * MINUTE);
        let far_future = t(1_000 * MINUTE);
        let limit = t(105 * MINUTE);
        assert_eq!(
            event_time(
                EventKind::End,
                t(99 * MINUTE),
                Some(far_future),
                None,
                received
            ),
            limit
        );
        assert_eq!(
            event_time(EventKind::Start, far_future, None, None, received),
            limit
        );
        // The start time used as the lower bound is clamped too.
        assert_eq!(
            event_time(EventKind::Update, far_future, None, None, received),
            limit
        );
        assert_eq!(
            event_time(EventKind::Heartbeat, t(0), None, Some(far_future), received),
            limit
        );
        // Within the skew allowance nothing changes.
        let soon = t(104 * MINUTE);
        assert_eq!(
            event_time(EventKind::End, t(0), Some(soon), None, received),
            soon
        );
    }

    /// The index holds text: one number in three spellings is three values.
    #[test]
    fn metadata_index_keeps_the_spelling_of_a_number() {
        let metadata = crate::json::parse(r#"{"a":1e-6,"b":1e-06,"c":0.000001}"#).unwrap();
        let index = metadata_index(metadata.as_object().unwrap());
        assert_eq!(
            index.into_iter().collect::<Vec<_>>(),
            [
                ("a".to_owned(), "1e-6".to_owned()),
                ("b".to_owned(), "1e-06".to_owned()),
                ("c".to_owned(), "0.000001".to_owned()),
            ]
        );
    }

    #[test]
    fn metadata_index_flattens_top_level_keys() {
        let long = "é".repeat(600);
        let metadata = json!({
            "thread_id": "t-1",
            "n": 3,
            "flag": true,
            "nested": {"b": [1, 2], "a": null},
            "empty": "",
            "long": long,
        });
        let index = metadata_index(metadata.as_object().unwrap());
        assert_eq!(index["thread_id"], "t-1");
        assert_eq!(index["n"], "3");
        assert_eq!(index["flag"], "true");
        assert_eq!(index["nested"], r#"{"a":null,"b":[1,2]}"#);
        assert_eq!(index["empty"], "");
        assert_eq!(index["long"].len(), 1_024);
        assert!(long.starts_with(&index["long"]));
    }

    #[test]
    fn payload_accessors_cover_every_field() {
        let mut fields = RunFields::default();
        for field in PayloadField::ALL {
            *fields.payload_mut(field) = Some(Payload::inline(format!("\"{field}\"")));
        }
        for field in PayloadField::ALL {
            assert_eq!(
                fields.payload(field).map(|p| p.text.as_str()),
                Some(format!("\"{field}\"").as_str())
            );
        }
    }

    #[test]
    fn event_kinds_print_their_storage_names() {
        assert_eq!(
            EventKind::ALL.map(|kind| kind.to_string()),
            ["start", "update", "end", "heartbeat"]
        );
    }

    #[test]
    fn event_sources_have_the_codes_of_their_storage_enum() {
        // ClickHouse: source Enum8('langsmith' = 1, 'otlp' = 2, 'orrery' = 3).
        for (code, source) in [
            (1, EventSource::Langsmith),
            (2, EventSource::Otlp),
            (3, EventSource::Orrery),
        ] {
            assert_eq!(source.code(), code);
            assert_eq!(EventSource::from_code(code), Some(source));
        }
        assert_eq!(EventSource::from_code(0), None);
        assert_eq!(EventSource::from_code(4), None);
    }
}
