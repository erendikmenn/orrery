//! Placing an operation in its trace: `trace_id`, the identity start time
//! and `dotted_order` (`docs/contracts/langsmith-compat.md` sections 4.3
//! and 4.6, `docs/contracts/data-model.md` section 3.1).
//!
//! - An operation with `dotted_order` is placed by it: the last segment
//!   names the run and its start time, the first the trace, the
//!   second-to-last the parent. A `dotted_order` that does not parse or
//!   contradicts `id`, `trace_id` or `parent_run_id` makes the operation
//!   invalid.
//! - A create without `dotted_order` and without a parent is a root:
//!   `trace_id = id` (unless sent), `dotted_order` its own segment.
//! - A create without `dotted_order` that names a parent goes into the
//!   parent's trace under the parent's `dotted_order`, once the parent's
//!   stored identity is known; a parent that is not stored leaves the run
//!   in a trace of its own, under a placeholder for the parent.
//! - An update without `dotted_order` is completed from the run's stored
//!   identity.

use orrery_core::dotted_order::{DottedOrder, DottedOrderError, segment_text};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::time::Timestamp;
use orrery_storage::StoredIdentity;

use crate::langsmith::fields::OpHead;
use crate::langsmith::op::{OpError, OpKind};

/// Where a run is in its trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// The trace.
    pub trace_id: TraceId,
    /// The identity start time.
    pub start_time: Timestamp,
    /// The canonical `dotted_order`, when known.
    pub dotted_order: Option<String>,
    /// The parent run, as sent or named by `dotted_order`.
    pub parent_run_id: Option<RunId>,
}

/// How an operation's placement is completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Draft {
    /// The operation places itself.
    Placed(Placement),
    /// A create that names only its parent: placed once the parent's
    /// stored identity is known ([`under_parent`]).
    UnderParent {
        /// The parent run.
        parent: RunId,
        /// The `trace_id` the operation sent, if any.
        trace_hint: Option<TraceId>,
        /// The run's start time.
        start_time: Timestamp,
    },
    /// An update without `dotted_order`: its stored identity places it
    /// ([`from_stored`]).
    Stored {
        /// The parent the operation sent, if any.
        parent_run_id: Option<RunId>,
    },
}

impl Draft {
    /// The start time when the operation itself says it (which is what
    /// attachment keys need while the request streams).
    pub fn start_time(&self) -> Option<Timestamp> {
        match self {
            Self::Placed(placement) => Some(placement.start_time),
            Self::UnderParent { start_time, .. } => Some(*start_time),
            Self::Stored { .. } => None,
        }
    }
}

fn dotted_order_error(err: DottedOrderError) -> OpError {
    let problem = match err {
        DottedOrderError::Empty => "is empty",
        DottedOrderError::InvalidSegment { .. } => "does not parse",
        DottedOrderError::RunIdMismatch => "does not end with the run's id",
        DottedOrderError::TraceIdMismatch => "does not start with the trace id",
        DottedOrderError::ParentRunIdMismatch => "does not name the parent run",
    };
    OpError::new("dotted_order", problem)
}

/// The draft placement of the operation with `head`.
pub fn draft(head: &OpHead) -> Result<Draft, OpError> {
    if let Some(text) = &head.dotted_order {
        let dotted = DottedOrder::parse(text).map_err(dotted_order_error)?;
        dotted
            .validate(head.id, head.trace_id, head.parent_run_id)
            .map_err(dotted_order_error)?;
        return Ok(Draft::Placed(Placement {
            trace_id: dotted.trace_id(),
            start_time: dotted.start_time(),
            parent_run_id: head.parent_run_id.or_else(|| dotted.parent_run_id()),
            dotted_order: Some(dotted.to_text()),
        }));
    }
    match head.kind {
        OpKind::Patch => Ok(Draft::Stored {
            parent_run_id: head.parent_run_id,
        }),
        OpKind::Post => {
            let start_time = head.start_time.ok_or(OpError::new(
                "start_time",
                "is required without dotted_order",
            ))?;
            if let Some(parent) = head.parent_run_id {
                return Ok(Draft::UnderParent {
                    parent,
                    trace_hint: head.trace_id,
                    start_time,
                });
            }
            let own = TraceId::from_uuid(head.id.as_uuid());
            let trace_id = head.trace_id.unwrap_or(own);
            Ok(Draft::Placed(Placement {
                trace_id,
                start_time,
                dotted_order: (trace_id == own).then(|| segment_text(start_time, head.id)),
                parent_run_id: None,
            }))
        }
    }
}

/// The placement of run `run_id`, a create that named only `parent`,
/// given the parent's stored identity (`None` when it is not stored).
pub fn under_parent(
    run_id: RunId,
    parent: RunId,
    trace_hint: Option<TraceId>,
    start_time: Timestamp,
    stored: Option<&StoredIdentity>,
) -> Placement {
    let own_trace = TraceId::from_uuid(run_id.as_uuid());
    let (trace_id, dotted_order) = match stored {
        Some(stored) if trace_hint.is_none_or(|hint| hint == stored.identity.trace_id) => {
            let dotted = stored
                .dotted_order
                .as_deref()
                .and_then(|text| DottedOrder::parse(text).ok())
                .filter(|dotted| dotted.run_id() == parent)
                .map(|dotted| dotted.child(start_time, run_id).to_text());
            (stored.identity.trace_id, dotted)
        }
        // An unknown parent, or the operation names another trace than
        // its parent's: it is kept where it says it is.
        _ => (trace_hint.unwrap_or(own_trace), None),
    };
    Placement {
        trace_id,
        start_time,
        dotted_order,
        parent_run_id: Some(parent),
    }
}

/// The placement of an update without `dotted_order`, from its run's
/// stored identity.
pub fn from_stored(stored: &StoredIdentity, parent_run_id: Option<RunId>) -> Placement {
    Placement {
        trace_id: stored.identity.trace_id,
        start_time: stored.identity.start_time,
        dotted_order: None,
        parent_run_id,
    }
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{ProjectId, WorkspaceId};
    use orrery_core::run::RunIdentity;

    use super::*;

    const ROOT: &str = "20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de";
    const CHILD: &str = "20261027T174424932511Z01a17e76-9c65-7000-8000-000000000002";

    fn run(text: &str) -> RunId {
        text.get(22..).unwrap().parse().unwrap()
    }

    fn head(kind: OpKind, id: RunId) -> OpHead {
        OpHead {
            kind,
            id,
            trace_id: None,
            dotted_order: None,
            parent_run_id: None,
            start_time: None,
            session_id: None,
            session_name: None,
        }
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn dotted_order_places_the_run() {
        let child = run(CHILD);
        let mut h = head(OpKind::Post, child);
        h.dotted_order = Some(format!("{ROOT}.{CHILD}"));
        h.trace_id = Some(TraceId::from_uuid(run(ROOT).as_uuid()));
        let Draft::Placed(placement) = draft(&h).unwrap() else {
            panic!("placed")
        };
        assert_eq!(placement.trace_id.as_uuid(), run(ROOT).as_uuid());
        assert_eq!(placement.start_time, at("2026-10-27T17:44:24.932511Z"));
        assert_eq!(placement.parent_run_id, Some(run(ROOT)));
        assert_eq!(
            placement.dotted_order.as_deref(),
            Some(format!("{ROOT}.{CHILD}").as_str())
        );
    }

    #[test]
    fn contradicting_dotted_orders_are_invalid() {
        let child = run(CHILD);
        let cases = [
            (format!("{ROOT}.{CHILD}"), Some(RunId::new_v7()), None),
            (format!("{ROOT}.{CHILD}"), None, Some(TraceId::new_v7())),
            ("garbage".to_owned(), None, None),
            (ROOT.to_owned(), None, None),
        ];
        for (dotted, parent, trace) in cases {
            let mut h = head(OpKind::Post, child);
            h.dotted_order = Some(dotted);
            h.parent_run_id = parent;
            h.trace_id = trace;
            assert_eq!(draft(&h).unwrap_err().field, "dotted_order");
        }
    }

    #[test]
    fn creates_without_dotted_order_are_roots_or_wait_for_their_parent() {
        let id = RunId::new_v7();
        let start = at("2026-10-27T17:44:24.5Z");
        let mut h = head(OpKind::Post, id);
        assert_eq!(draft(&h).unwrap_err().field, "start_time");
        h.start_time = Some(start);
        let Draft::Placed(root) = draft(&h).unwrap() else {
            panic!("placed")
        };
        assert_eq!(root.trace_id.as_uuid(), id.as_uuid());
        assert_eq!(root.dotted_order, Some(segment_text(start, id)));

        // A trace id other than its own: no dotted_order can be built.
        h.trace_id = Some(TraceId::new_v7());
        let Draft::Placed(other) = draft(&h).unwrap() else {
            panic!("placed")
        };
        assert_eq!(other.dotted_order, None);

        let parent = RunId::new_v7();
        h.trace_id = None;
        h.parent_run_id = Some(parent);
        assert_eq!(
            draft(&h).unwrap(),
            Draft::UnderParent {
                parent,
                trace_hint: None,
                start_time: start
            }
        );
        assert_eq!(draft(&h).unwrap().start_time(), Some(start));
        assert_eq!(
            draft(&head(OpKind::Patch, id)).unwrap(),
            Draft::Stored {
                parent_run_id: None
            }
        );
    }

    fn stored(run_id: RunId, dotted: Option<String>) -> StoredIdentity {
        StoredIdentity {
            identity: RunIdentity {
                workspace_id: WorkspaceId::new_v7(),
                project_id: ProjectId::new_v7(),
                trace_id: TraceId::from_uuid(run(ROOT).as_uuid()),
                run_id,
                start_time: at("2026-10-27T17:44:24.932511Z"),
            },
            has_start: true,
            last_received_at: at("2026-10-27T17:44:24.932511Z"),
            dotted_order: dotted,
        }
    }

    #[test]
    fn children_go_under_their_stored_parent() {
        let parent = run(CHILD);
        let parent_stored = stored(parent, Some(format!("{ROOT}.{CHILD}")));
        let id = RunId::new_v7();
        let start = at("2026-10-27T17:44:25Z");
        let placement = under_parent(id, parent, None, start, Some(&parent_stored));
        assert_eq!(placement.trace_id, parent_stored.identity.trace_id);
        assert_eq!(
            placement.dotted_order.unwrap(),
            format!("{ROOT}.{CHILD}.{}", segment_text(start, id))
        );
        assert_eq!(placement.parent_run_id, Some(parent));

        // A parent without a stored dotted_order (an OTLP run).
        let otlp = stored(parent, None);
        let placement = under_parent(id, parent, None, start, Some(&otlp));
        assert_eq!(placement.trace_id, otlp.identity.trace_id);
        assert_eq!(placement.dotted_order, None);

        // An unknown parent: a trace of its own, the parent kept.
        let placement = under_parent(id, parent, None, start, None);
        assert_eq!(placement.trace_id.as_uuid(), id.as_uuid());
        assert_eq!(placement.parent_run_id, Some(parent));
        assert_eq!(placement.dotted_order, None);

        // A trace hint that disagrees with the parent wins.
        let hint = TraceId::new_v7();
        let placement = under_parent(id, parent, Some(hint), start, Some(&parent_stored));
        assert_eq!(placement.trace_id, hint);

        let from = from_stored(&parent_stored, None);
        assert_eq!(from.start_time, parent_stored.identity.start_time);
        assert_eq!(from.trace_id, parent_stored.identity.trace_id);
    }
}
