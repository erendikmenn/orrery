//! The merge rule (`docs/contracts/data-model.md` section 5.3) and the
//! derived fields (section 5.5).
//!
//! This is the reference implementation: storage engines implement the
//! same rule natively (ClickHouse with `argMaxIf` states) and are tested
//! against it.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::run::event::{EventKind, RunEvent, RunFields, RunIdentity};
use crate::time::Timestamp;

/// The key that orders a run's events for the merge, compared
/// lexicographically: `(precedence, event_time, phase, seq, event_id
/// bytes)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MergeKey {
    /// 0 for heartbeats, 1 otherwise.
    pub precedence: u8,
    /// The event's ordering time.
    pub event_time: Timestamp,
    /// start 1 < update 2 < end 3 (heartbeat 4).
    pub phase: u8,
    /// The server sequence number.
    pub seq: u64,
    /// The event id in RFC 9562 byte order.
    pub event_id: [u8; 16],
}

impl RunEvent {
    /// The event's merge key.
    pub fn merge_key(&self) -> MergeKey {
        MergeKey {
            precedence: self.kind.precedence(),
            event_time: self.event_time,
            phase: self.kind.phase(),
            seq: self.seq,
            event_id: *self.event_id.as_bytes(),
        }
    }
}

/// The derived status of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// No end time and no error yet.
    Pending,
    /// Ended without an error.
    Success,
    /// An event set `error`.
    Error,
    /// Reserved: a heartbeat-enabled run whose heartbeats stopped.
    Zombie,
}

impl RunStatus {
    /// Every status.
    pub const ALL: [Self; 4] = [Self::Pending, Self::Success, Self::Error, Self::Zombie];

    /// The name used in storage and the API.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Success => "success",
            Self::Error => "error",
            Self::Zombie => "zombie",
        }
    }

    /// The status of a run with or without an error and an end time:
    /// `error` if an error is set, else `success` if it ended, else
    /// `pending`.
    pub const fn derive(has_error: bool, has_end_time: bool) -> Self {
        if has_error {
            Self::Error
        } else if has_end_time {
            Self::Success
        } else {
            Self::Pending
        }
    }
}

/// The latency of a run in milliseconds: `end_time - start_time`, at least
/// zero (a JS `end_time` can precede its `start_time` by less than a
/// millisecond).
#[allow(clippy::cast_precision_loss)]
pub fn latency_ms(start_time: Timestamp, end_time: Timestamp) -> f64 {
    end_time.micros_since(start_time).max(0) as f64 / 1_000.0
}

/// Bookkeeping aggregated over all events of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventStats {
    /// A start (LangSmith create) was received.
    pub has_start: bool,
    /// Number of events, duplicates included.
    pub event_count: u64,
    /// Earliest event time.
    pub first_event_time: Timestamp,
    /// Latest event time.
    pub last_event_time: Timestamp,
    /// Earliest receive time.
    pub first_received_at: Timestamp,
    /// Latest receive time.
    pub last_received_at: Timestamp,
    /// Latest heartbeat event time (the producer's time).
    pub last_heartbeat_at: Option<Timestamp>,
    /// Latest heartbeat receive time (for zombie detection).
    pub last_heartbeat_received_at: Option<Timestamp>,
}

/// The merged state of one run.
#[derive(Clone, Debug, PartialEq)]
pub struct MergedRun {
    /// The run identity.
    pub identity: RunIdentity,
    /// Every field's current value.
    pub fields: RunFields,
    /// Event bookkeeping.
    pub stats: EventStats,
}

macro_rules! take_provided {
    ($merged:expr, $fields:expr, $($field:ident).+) => {
        if let Some(value) = &$fields.$($field).+ {
            $merged.$($field).+ = Some(value.clone());
        }
    };
}

impl MergedRun {
    /// Merges events into runs, one per distinct identity, ordered by
    /// identity. Any order, duplication or replay of the same events gives
    /// the same result (apart from `event_count`, which counts
    /// duplicates).
    pub fn merge<'a>(events: impl IntoIterator<Item = &'a RunEvent>) -> Vec<Self> {
        let mut groups: HashMap<RunIdentity, Vec<&RunEvent>> = HashMap::new();
        for event in events {
            groups.entry(event.identity).or_default().push(event);
        }
        let mut runs: Vec<Self> = groups
            .into_iter()
            .map(|(identity, events)| Self::merge_run(identity, events))
            .collect();
        runs.sort_by_key(|run| run.identity);
        runs
    }

    fn merge_run(identity: RunIdentity, mut events: Vec<&RunEvent>) -> Self {
        events.sort_by_key(|event| event.merge_key());
        let mut fields = RunFields::default();
        for event in &events {
            let provided = &event.fields;
            take_provided!(fields, provided, name);
            take_provided!(fields, provided, run_type);
            take_provided!(fields, provided, parent_run_id);
            take_provided!(fields, provided, dotted_order);
            take_provided!(fields, provided, end_time);
            take_provided!(fields, provided, first_token_time);
            take_provided!(fields, provided, reference_example_id);
            take_provided!(fields, provided, thread_id);
            take_provided!(fields, provided, model);
            take_provided!(fields, provided, provider);
            take_provided!(fields, provided, tags);
            take_provided!(fields, provided, metadata);
            take_provided!(fields, provided, inputs);
            take_provided!(fields, provided, outputs);
            take_provided!(fields, provided, error);
            take_provided!(fields, provided, events);
            take_provided!(fields, provided, extra);
            take_provided!(fields, provided, serialized);
            take_provided!(fields, provided, tokens.prompt_tokens);
            take_provided!(fields, provided, tokens.completion_tokens);
            take_provided!(fields, provided, tokens.total_tokens);
            take_provided!(fields, provided, cost.prompt_cost);
            take_provided!(fields, provided, cost.completion_cost);
            take_provided!(fields, provided, cost.total_cost);
            take_provided!(fields, provided, usage_details);
            take_provided!(fields, provided, attributes);
            take_provided!(fields, provided, links);
        }

        let first = events.first().map_or(identity.start_time, |e| e.event_time);
        let mut stats = EventStats {
            has_start: false,
            event_count: 0,
            first_event_time: first,
            last_event_time: first,
            first_received_at: events.first().map_or(first, |e| e.received_at),
            last_received_at: events.first().map_or(first, |e| e.received_at),
            last_heartbeat_at: None,
            last_heartbeat_received_at: None,
        };
        for event in &events {
            stats.has_start |= event.kind == EventKind::Start;
            stats.event_count += 1;
            stats.first_event_time = stats.first_event_time.min(event.event_time);
            stats.last_event_time = stats.last_event_time.max(event.event_time);
            stats.first_received_at = stats.first_received_at.min(event.received_at);
            stats.last_received_at = stats.last_received_at.max(event.received_at);
            if event.kind == EventKind::Heartbeat {
                stats.last_heartbeat_at = stats.last_heartbeat_at.max(Some(event.event_time));
                stats.last_heartbeat_received_at = stats
                    .last_heartbeat_received_at
                    .max(Some(event.received_at));
            }
        }
        Self {
            identity,
            fields,
            stats,
        }
    }

    /// `error` if an error is set, else `success` if an end time is set,
    /// else `pending`.
    pub fn status(&self) -> RunStatus {
        RunStatus::derive(self.fields.error.is_some(), self.fields.end_time.is_some())
    }

    /// Whether the run has no parent.
    pub fn is_root(&self) -> bool {
        self.fields.parent_run_id.is_none()
    }

    /// Milliseconds from start to end; `None` while open.
    pub fn latency_ms(&self) -> Option<f64> {
        self.fields
            .end_time
            .map(|end| latency_ms(self.identity.start_time, end))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;
    use crate::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId};
    use crate::run::event::EventSource;
    use crate::run::payload::Payload;

    fn identity() -> RunIdentity {
        RunIdentity {
            workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(1)),
            project_id: ProjectId::from_uuid(Uuid::from_u128(2)),
            trace_id: TraceId::from_uuid(Uuid::from_u128(3)),
            run_id: RunId::from_uuid(Uuid::from_u128(3)),
            start_time: Timestamp::from_micros(1_000),
        }
    }

    fn event(kind: EventKind, event_time: i64, seq: u64, id: u128) -> RunEvent {
        RunEvent {
            identity: identity(),
            event_id: EventId::from_uuid(Uuid::from_u128(id)),
            seq,
            kind,
            event_time: Timestamp::from_micros(event_time),
            received_at: Timestamp::from_micros(event_time + 10),
            source: EventSource::Langsmith,
            request_id: RequestId::from_uuid(Uuid::from_u128(id)),
            fields: RunFields::default(),
        }
    }

    fn named(mut event: RunEvent, name: &str) -> RunEvent {
        event.fields.name = Some(name.to_owned());
        event
    }

    fn merged(events: &[RunEvent]) -> MergedRun {
        let mut runs = MergedRun::merge(events);
        assert_eq!(runs.len(), 1);
        runs.remove(0)
    }

    #[test]
    fn open_runs_are_pending_and_end_before_start_merges() {
        let mut start = named(event(EventKind::Start, 1_000, 1, 1), "agent");
        start.fields.inputs = Some(Payload::inline(r#"{"q":1}"#));
        let mut end = event(EventKind::End, 5_000, 2, 2);
        end.fields.end_time = Some(Timestamp::from_micros(5_000));
        end.fields.outputs = Some(Payload::inline(r#"{"a":2}"#));

        let open = merged(std::slice::from_ref(&start));
        assert_eq!(open.status(), RunStatus::Pending);
        assert_eq!(open.latency_ms(), None);
        assert!(open.stats.has_start);

        let only_end = merged(std::slice::from_ref(&end));
        assert_eq!(only_end.status(), RunStatus::Success);
        assert_eq!(only_end.fields.name, None);
        assert!(!only_end.stats.has_start);

        let done = merged(&[end, start]);
        assert_eq!(done.fields.name.as_deref(), Some("agent"));
        assert_eq!(done.fields.inputs.as_ref().unwrap().text, r#"{"q":1}"#);
        assert_eq!(done.latency_ms(), Some(4.0));
        assert_eq!(done.stats.event_count, 2);
        assert_eq!(done.stats.first_event_time, Timestamp::from_micros(1_000));
        assert_eq!(done.stats.last_received_at, Timestamp::from_micros(5_010));
    }

    #[test]
    fn nulls_never_overwrite_and_empty_values_do() {
        let mut first = named(event(EventKind::Start, 1_000, 1, 1), "first");
        first.fields.tags = Some(vec!["a".to_owned()]);
        let mut second = event(EventKind::Update, 2_000, 2, 2);
        second.fields.tags = Some(Vec::new());
        let run = merged(&[first, second]);
        assert_eq!(run.fields.name.as_deref(), Some("first"));
        assert_eq!(run.fields.tags, Some(Vec::new()));
    }

    #[test]
    fn ties_break_on_phase_then_seq_then_event_id() {
        // Equal event time: the end wins whatever the seq.
        let start = named(event(EventKind::Start, 1_000, 9, 1), "start");
        let end = named(event(EventKind::End, 1_000, 1, 2), "end");
        assert_eq!(merged(&[start, end]).fields.name.as_deref(), Some("end"));
        // Equal time and phase: the greater seq wins.
        let a = named(event(EventKind::Update, 1_000, 5, 1), "a");
        let b = named(event(EventKind::Update, 1_000, 6, 2), "b");
        assert_eq!(merged(&[b, a]).fields.name.as_deref(), Some("b"));
        // Equal seq too: the greater event id in byte order wins.
        let low = named(event(EventKind::Update, 1_000, 5, 0x01 << 120), "low");
        let high = named(event(EventKind::Update, 1_000, 5, 0x02 << 120), "high");
        assert_eq!(merged(&[high, low]).fields.name.as_deref(), Some("high"));
        // A later event time beats a greater seq.
        let later = named(event(EventKind::Update, 2_000, 1, 1), "later");
        let bigger_seq = named(event(EventKind::Update, 1_500, 99, 2), "seq");
        assert_eq!(
            merged(&[later, bigger_seq]).fields.name.as_deref(),
            Some("later")
        );
    }

    #[test]
    fn heartbeat_snapshots_are_provisional() {
        let mut beat = event(EventKind::Heartbeat, 9_000, 9, 3);
        beat.fields.outputs = Some(Payload::inline(r#"{"partial":true}"#));
        beat.fields.tokens.total_tokens = Some(5);
        let open = merged(std::slice::from_ref(&beat));
        assert_eq!(
            open.fields.outputs.as_ref().unwrap().text,
            r#"{"partial":true}"#
        );
        assert_eq!(
            open.stats.last_heartbeat_at,
            Some(Timestamp::from_micros(9_000))
        );
        assert_eq!(
            open.stats.last_heartbeat_received_at,
            Some(Timestamp::from_micros(9_010))
        );

        let mut end = event(EventKind::End, 5_000, 1, 2);
        end.fields.end_time = Some(Timestamp::from_micros(5_000));
        end.fields.outputs = Some(Payload::inline(r#"{"final":true}"#));
        let run = merged(&[beat, end]);
        assert_eq!(run.fields.outputs.unwrap().text, r#"{"final":true}"#);
        // A field only the heartbeat provides still shows.
        assert_eq!(run.fields.tokens.total_tokens, Some(5));
    }

    #[test]
    fn errors_win_over_success_and_latency_is_clamped() {
        let mut end = event(EventKind::End, 900, 1, 1);
        end.fields.end_time = Some(Timestamp::from_micros(900));
        let mut failed = event(EventKind::Update, 2_000, 2, 2);
        failed.fields.error = Some(Payload::inline("\"boom\""));
        let run = merged(&[end, failed]);
        assert_eq!(run.status(), RunStatus::Error);
        assert_eq!(run.latency_ms(), Some(0.0));
        assert!(run.is_root());
    }

    #[test]
    fn conflicting_identities_stay_separate() {
        let a = event(EventKind::Start, 1_000, 1, 1);
        let mut b = event(EventKind::Start, 1_000, 2, 2);
        b.identity.project_id = ProjectId::from_uuid(Uuid::from_u128(99));
        assert_eq!(MergedRun::merge(&[a, b]).len(), 2);
        assert!(MergedRun::merge(&[]).is_empty());
    }

    #[test]
    fn statuses_have_stable_names() {
        assert_eq!(RunStatus::derive(true, true), RunStatus::Error);
        assert_eq!(RunStatus::derive(false, true), RunStatus::Success);
        assert_eq!(RunStatus::derive(false, false), RunStatus::Pending);
        for status in RunStatus::ALL {
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{}\"", status.as_str())
            );
        }
    }

    /// Random events of one run: every field provided or not, with unique
    /// event ids (one merge key, one content).
    fn arbitrary_events() -> impl Strategy<Value = Vec<RunEvent>> {
        let one = (
            0_u8..4,
            0_i64..6,
            0_u64..4,
            proptest::option::of("[a-c]{0,2}"),
            proptest::option::of(0_u64..3),
            proptest::option::of(proptest::collection::vec("[xy]", 0..2)),
            proptest::option::of(0_i64..6),
            any::<bool>(),
        );
        proptest::collection::vec(one, 1..7).prop_map(|specs| {
            specs
                .into_iter()
                .enumerate()
                .map(
                    |(index, (kind, time, seq, name, tokens, tags, end, error))| {
                        let kind = EventKind::ALL[usize::from(kind)];
                        let mut event = event(kind, time * 100, seq, index as u128 + 1);
                        event.fields.name = name;
                        event.fields.tokens.total_tokens = tokens;
                        event.fields.tags = tags;
                        event.fields.end_time = end.map(|e| Timestamp::from_micros(e * 100));
                        if error {
                            event.fields.error = Some(Payload::inline(format!("\"e{index}\"")));
                        }
                        event
                    },
                )
                .collect()
        })
    }

    proptest! {
        #[test]
        fn merge_is_order_independent(events in arbitrary_events(), seed in any::<u64>()) {
            let expected = merged(&events);
            let mut shuffled = events.clone();
            // A deterministic Fisher-Yates shuffle driven by the seed.
            let mut state = seed | 1;
            for i in (1..shuffled.len()).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let j = usize::try_from(state % (i as u64 + 1)).unwrap();
                shuffled.swap(i, j);
            }
            prop_assert_eq!(merged(&shuffled), expected);
        }

        #[test]
        fn merge_is_idempotent_under_duplicates(events in arbitrary_events()) {
            let once = merged(&events);
            let mut twice = events.clone();
            twice.extend(events.iter().cloned());
            let doubled = merged(&twice);
            prop_assert_eq!(&doubled.fields, &once.fields);
            prop_assert_eq!(doubled.stats.event_count, once.stats.event_count * 2);
            prop_assert_eq!(doubled.status(), once.status());
        }

        #[test]
        fn each_field_comes_from_the_greatest_providing_event(events in arbitrary_events()) {
            let run = merged(&events);
            let expected = events
                .iter()
                .filter(|e| e.fields.name.is_some())
                .max_by_key(|e| e.merge_key())
                .and_then(|e| e.fields.name.clone());
            prop_assert_eq!(run.fields.name, expected);
            // A heartbeat value shows only while no other kind provides it.
            let non_heartbeat = events
                .iter()
                .any(|e| e.kind != EventKind::Heartbeat && e.fields.tags.is_some());
            if non_heartbeat {
                let winner = events
                    .iter()
                    .filter(|e| e.fields.tags.is_some())
                    .max_by_key(|e| e.merge_key())
                    .unwrap();
                prop_assert_ne!(winner.kind, EventKind::Heartbeat);
            }
        }
    }
}
