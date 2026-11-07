//! F-02: `/runs/batch` and single-operation bodies, from bytes to placed
//! operations. Operations decoded never exceed the prescan's count, which
//! is what the request was admitted and charged for.

use orrery_ingest::json;
use orrery_ingest::langsmith::batch::{parse_batch, parse_single};
use orrery_ingest::langsmith::fields::normalize;
use orrery_ingest::langsmith::identity::draft;
use orrery_ingest::langsmith::op::{OpKind, RunOp};
use orrery_ingest::shape::json_array_elements;
use serde_json::{Map, Value};

/// A decoded operation: its head and fields normalize, and whatever draft
/// it gets is storable.
fn operation(kind: OpKind, object: Map<String, Value>, id_wins: bool) {
    let Ok(op) = RunOp::decode(kind, object, None, id_wins) else {
        return;
    };
    let id = op.id;
    assert_eq!(op.kind, kind);
    for time in [op.start_time, op.end_time].into_iter().flatten() {
        assert!(time.is_storable());
    }
    let (head, fields) = normalize(op);
    assert_eq!(head.id, id);
    for payload in [&fields.inputs, &fields.outputs, &fields.extra, &fields.events]
        .into_iter()
        .flatten()
    {
        // Canonical text is what storage and search read.
        let value = json::parse(payload.text.as_bytes()).expect("a payload's text is JSON");
        assert_eq!(json::canonical(&value), payload.text);
    }
    let _ = draft(&head);
}

pub fn run(data: &[u8]) {
    let text = json::repair(data);
    let prescan = json_array_elements(&text, &[&["post", "patch"]]);
    if let Ok(ops) = parse_batch(data) {
        assert!(ops.len() <= prescan, "{} ops, prescan {prescan}: {text:?}", ops.len());
        let posts = ops.iter().take_while(|(kind, _)| *kind == OpKind::Post).count();
        assert!(ops[posts..].iter().all(|(kind, _)| *kind == OpKind::Patch));
        for (kind, op) in ops {
            if let Ok(object) = op {
                operation(kind, object, false);
            }
        }
    }
    if let Ok(object) = parse_single(data) {
        operation(OpKind::Post, object.clone(), false);
        operation(OpKind::Patch, object, true);
    }
}
