//! Updates waiting for their run's project
//! (`docs/contracts/langsmith-compat.md` section 4.7).
//!
//! A batched LangSmith update that names no project belongs to its run's
//! project, which only the run's create says. When neither the same
//! request, the identity cache nor the trace store knows the run yet (its
//! create is in a later request), the update's event is kept here, fully
//! built except for the project. The request is acknowledged: its body is
//! already in the archive. The queue is resolved again at every tick for
//! up to [`DEFER_WINDOW`] of receive time; then the event is written to
//! the `default` project with a warning. The queue is bounded in bytes; an
//! event that does not fit is written to `default` at once.

use std::sync::Mutex;
use std::time::Duration;

use orrery_core::ids::WorkspaceScope;
use orrery_core::run::{RunAttachment, RunEvent};

/// How long a deferred update waits for its run, in receive time.
pub const DEFER_WINDOW: Duration = Duration::from_secs(60);

/// An update waiting for its run's project.
#[derive(Clone, Debug)]
pub struct DeferredEvent {
    /// The workspace.
    pub scope: WorkspaceScope,
    /// The event, complete except for `identity.project_id`. A replay also
    /// holds updates that named their project, with that project set.
    pub event: RunEvent,
    /// The run's attachments sent with the update.
    pub attachments: Vec<RunAttachment>,
}

impl DeferredEvent {
    /// The memory the event holds, roughly.
    pub fn bytes(&self) -> usize {
        let fields = &self.event.fields;
        let payloads: usize = orrery_core::run::PayloadField::ALL
            .iter()
            .filter_map(|field| fields.payload(*field))
            .map(|payload| payload.text.len() + 128)
            .sum();
        512 + payloads
            + fields.usage_details.as_ref().map_or(0, String::len)
            + fields.dotted_order.as_ref().map_or(0, String::len)
            + self.attachments.len() * 256
    }
}

/// The bounded queue of deferred updates.
#[derive(Debug)]
pub struct DeferredQueue {
    state: Mutex<State>,
    max_bytes: usize,
}

#[derive(Debug, Default)]
struct State {
    events: Vec<DeferredEvent>,
    bytes: usize,
}

impl DeferredQueue {
    /// A queue holding at most `max_bytes` of events.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            max_bytes,
        }
    }

    /// Queues `events`; returns those that did not fit.
    pub fn push(&self, events: Vec<DeferredEvent>) -> Vec<DeferredEvent> {
        let Ok(mut state) = self.state.lock() else {
            return events;
        };
        let mut overflow = Vec::new();
        for event in events {
            let bytes = event.bytes();
            if state.bytes + bytes > self.max_bytes {
                overflow.push(event);
            } else {
                state.bytes += bytes;
                state.events.push(event);
            }
        }
        overflow
    }

    /// Takes every queued event.
    pub fn take(&self) -> Vec<DeferredEvent> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |mut state| {
                state.bytes = 0;
                std::mem::take(&mut state.events)
            },
        )
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        self.state.lock().map_or(0, |state| state.events.len())
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceId};
    use orrery_core::run::{EventKind, EventSource, Payload, RunFields, RunIdentity};
    use orrery_core::time::Timestamp;

    use super::*;

    fn event(payload_bytes: usize) -> DeferredEvent {
        let workspace = WorkspaceId::new_v7();
        #[allow(clippy::disallowed_methods)]
        let scope = WorkspaceScope::new(workspace);
        let request_id = RequestId::new_v7();
        DeferredEvent {
            scope,
            event: RunEvent {
                identity: RunIdentity {
                    workspace_id: workspace,
                    project_id: ProjectId::from_uuid(uuid::Uuid::nil()),
                    trace_id: TraceId::new_v7(),
                    run_id: RunId::new_v7(),
                    start_time: Timestamp::now(),
                },
                event_id: EventId::derive(request_id, 0),
                seq: 1,
                kind: EventKind::End,
                event_time: Timestamp::now(),
                received_at: Timestamp::now(),
                source: EventSource::Langsmith,
                request_id,
                fields: RunFields {
                    outputs: Some(Payload::inline("x".repeat(payload_bytes))),
                    ..RunFields::default()
                },
            },
            attachments: Vec::new(),
        }
    }

    #[test]
    fn the_queue_is_bounded_in_bytes() {
        let queue = DeferredQueue::new(10_000);
        assert!(queue.is_empty());
        let overflow = queue.push(vec![event(4_000), event(4_000), event(4_000)]);
        assert_eq!(overflow.len(), 1);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.take().len(), 2);
        assert!(queue.is_empty());
        // Taking frees the space.
        assert!(queue.push(vec![event(4_000)]).is_empty());
    }
}
