//! MRG-001: classify actual decoded LangSmith operations without stores.
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::time::Duration;

use bytes::Bytes;
use orrery_blob::ArchiveProtocol;
use orrery_core::ids::{RequestId, WorkspaceId};
use serde_json::json;

use super::*;
use crate::body::ContentEncoding;
use crate::budget::MemoryBudget;
use crate::langsmith::fields::normalize;
use crate::langsmith::op::RunOp;

#[test]
fn acceptance_langsmith_event_kinds_ignore_wire_hints_and_classify_end_presence() {
    let start = Timestamp::parse("2026-10-29T12:00:00Z").unwrap();
    let end = start.saturating_add_micros(1);
    for (operation, ended, expected) in [
        (OpKind::Post, false, EventKind::Start),
        (OpKind::Post, true, EventKind::Start),
        (OpKind::Patch, false, EventKind::Update),
        (OpKind::Patch, true, EventKind::End),
    ] {
        let id = RunId::new_v7();
        let project = ProjectId::new_v7();
        let body = json!({
            "id": id, "trace_id": id, "name": "classification", "run_type": "chain",
            "start_time": start, "end_time": ended.then_some(end),
            "dotted_order": format!("20261029T120000000000Z{id}"),
            // Unknown wire fields must never manufacture a reserved heartbeat.
            "kind": "heartbeat", "event_kind": "heartbeat"
        });
        let op = RunOp::decode(operation, body.as_object().unwrap().clone(), None, false).unwrap();
        let (head, fields) = normalize(op);
        let draft = identity::draft(&head).unwrap();
        let candidate = Candidate {
            index: 0,
            head,
            fields,
            draft,
            attachments: Vec::new(),
        };
        let budget = MemoryBudget::new(1_048_576, Duration::from_millis(1));
        let request = InFlight {
            scope: WorkspaceScope::new(WorkspaceId::new_v7()),
            job_trace: None,
            request_id: RequestId::new_v7(),
            received_at: end,
            protocol: ArchiveProtocol::LangsmithBatch,
            path: "/runs/batch".to_owned(),
            content_type: None,
            content_encoding: None,
            encoding: ContentEncoding::Identity,
            raw: Bytes::new(),
            reservation: budget.reservation(),
            urgent: false,
            mapping_rules: 1,
            project_hint: None,
            span: tracing::Span::none(),
            pinned_seq: None,
            replay: false,
            replay_state: None,
            rejected_feedback: Vec::new(),
            feedback_materialized: false,
            redaction: None,
            removed_keys: Vec::new(),
            scrubbed_ops: Vec::new(),
        };
        let mut known = Known {
            created_in: HashMap::new(),
            stored: HashMap::new(),
            cached: HashMap::new(),
            placed_creates: HashMap::new(),
            created: HashSet::new(),
            window: (start, end),
            request: &request,
            seq: SeqBlock { base: 17, count: 1 },
        };
        let Placed::Event(event, attachments) = known.place(candidate, Some(Ok(project))).unwrap()
        else {
            panic!("valid operation must produce an event")
        };
        assert_eq!(event.kind, expected);
        assert_ne!(event.kind, EventKind::Heartbeat);
        assert_eq!(event.identity.run_id, id);
        assert_eq!(event.identity.project_id, project);
        assert_eq!(event.fields.name.as_deref(), Some("classification"));
        assert_eq!(event.fields.end_time, ended.then_some(end));
        assert_eq!(event.seq, 17);
        assert!(attachments.is_empty());
    }
}
