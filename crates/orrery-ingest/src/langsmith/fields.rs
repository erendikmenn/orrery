//! From a LangSmith operation to the run fields of an event
//! (`docs/contracts/data-model.md` sections 4.1, 7 and 9).
//!
//! Payloads become canonical JSON text (offloaded later, once the event's
//! identity is known); `extra` also yields the metadata index, the thread
//! id, the model and the provider; `outputs` and `extra` yield token
//! usage; `events` yields the first-token time. A derived field is only
//! provided when its source is, so an event without `extra` never clears
//! the thread id another event set. A patch's empty `extra` provides nothing
//! (`docs/contracts/langsmith-compat.md` section 4.2).

use orrery_core::ids::RunId;
use orrery_core::metrics::metrics;
use orrery_core::run::{Payload, RunFields, RunType, metadata_index};
use orrery_core::thread::thread_id_from_metadata;
use orrery_core::time::Timestamp;
use orrery_core::usage::usage_from_langsmith_with;
use serde_json::{Map, Value};

use crate::json::canonical;
use crate::langsmith::op::{OpKind, RunOp, timestamp};

/// The first version of the mapping rules that reads an empty `extra` on a
/// patch as not provided.
const EMPTY_EXTRA_RULES: u32 = 5;

/// The identity-related part of an operation, resolved separately
/// ([`crate::langsmith::identity`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpHead {
    /// Create or update.
    pub kind: OpKind,
    /// The run.
    pub id: RunId,
    /// The trace, if sent.
    pub trace_id: Option<orrery_core::ids::TraceId>,
    /// `dotted_order` as sent.
    pub dotted_order: Option<String>,
    /// The parent run, if sent.
    pub parent_run_id: Option<RunId>,
    /// The `start_time` field.
    pub start_time: Option<Timestamp>,
    /// The project by id.
    pub session_id: Option<orrery_core::ids::ProjectId>,
    /// The project by name.
    pub session_name: Option<String>,
}

/// Splits an operation into its head and the fields its event provides.
/// `parent_run_id` and `dotted_order` are left unset in the fields; the
/// identity resolution sets them.
pub fn normalize(op: RunOp) -> (OpHead, RunFields) {
    let head = OpHead {
        kind: op.kind,
        id: op.id,
        trace_id: op.trace_id,
        dotted_order: op.dotted_order,
        parent_run_id: op.parent_run_id,
        start_time: op.start_time,
        session_id: op.session_id,
        session_name: op.session_name,
    };
    let outputs = op.outputs.map(Value::Object);
    let extra = op
        .extra
        .filter(|extra| {
            let provided = provides_extra(op.kind, extra);
            if !provided {
                metrics().ingest_ignored_empty_extras.inc();
            }
            provided
        })
        .map(Value::Object);
    let mut fields = RunFields {
        name: op.name,
        run_type: op.run_type.map(RunType::new),
        end_time: op.end_time,
        reference_example_id: op.reference_example_id,
        tags: op.tags,
        ..RunFields::default()
    };

    if let Some(Value::Object(extra)) = &extra {
        let metadata = extra.get("metadata").and_then(Value::as_object);
        fields.metadata = Some(metadata.map(metadata_index).unwrap_or_default());
        fields.thread_id = metadata.and_then(thread_id_from_metadata);
        fields.model = model(extra, metadata);
        fields.provider = metadata
            .and_then(|m| m.get("ls_provider"))
            .and_then(non_empty_string);
    }
    if outputs.is_some() || extra.is_some() {
        let usage = usage_from_langsmith_with(
            outputs.as_ref(),
            extra.as_ref(),
            crate::json::count_policy(),
        );
        fields.tokens = usage.tokens;
        fields.cost = usage.cost;
        fields.usage_details = usage.details.as_ref().map(canonical);
    }
    if let Some(events) = &op.events {
        fields.first_token_time = first_token_time(events);
    }

    fields.inputs = op.inputs.map(|inputs| payload(&Value::Object(inputs)));
    fields.outputs = outputs.as_ref().map(payload);
    fields.error = op.error.map(|error| payload(&Value::String(error)));
    fields.events = op.events.map(|events| payload(&Value::Array(events)));
    fields.extra = extra.as_ref().map(payload);
    fields.serialized = op
        .serialized
        .map(|serialized| payload(&Value::Object(serialized)));
    (head, fields)
}

/// Whether an operation's `extra` is a value: an SDK keeps the `extra` it
/// stamped on a post's copy only, so a patch's `{}` says nothing. A post's
/// `{}`, and any other `extra`, is one.
fn provides_extra(kind: OpKind, extra: &Map<String, Value>) -> bool {
    kind == OpKind::Post || !extra.is_empty() || crate::json::mapping_rules() < EMPTY_EXTRA_RULES
}

fn payload(value: &Value) -> Payload {
    Payload::inline(canonical(value))
}

fn non_empty_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The model: `extra.metadata.ls_model_name`, else
/// `extra.invocation_params.model`, else `...model_name`.
fn model(extra: &Map<String, Value>, metadata: Option<&Map<String, Value>>) -> Option<String> {
    let params = extra.get("invocation_params").and_then(Value::as_object);
    metadata
        .and_then(|m| m.get("ls_model_name"))
        .and_then(non_empty_string)
        .or_else(|| {
            params
                .and_then(|p| p.get("model"))
                .and_then(non_empty_string)
        })
        .or_else(|| {
            params
                .and_then(|p| p.get("model_name"))
                .and_then(non_empty_string)
        })
}

/// The time of the earliest `new_token` event.
fn first_token_time(events: &[Value]) -> Option<Timestamp> {
    events
        .iter()
        .filter(|event| event.get("name").and_then(Value::as_str) == Some("new_token"))
        .filter_map(|event| event.get("time").and_then(timestamp))
        .min()
}

#[cfg(test)]
mod tests {
    use orrery_core::usage::Usd;
    use serde_json::json;

    use super::*;

    fn op(kind: OpKind, body: Value) -> RunOp {
        let Value::Object(map) = body else {
            panic!("a test object")
        };
        RunOp::decode(kind, map, Some(RunId::new_v7()), false).unwrap()
    }

    #[test]
    fn payloads_become_canonical_text() {
        let (head, fields) = normalize(op(
            OpKind::Post,
            json!({
                "name": "llm",
                "run_type": "llm",
                "start_time": "2026-10-27T17:44:24Z",
                "session_name": "p",
                "inputs": {"b": "été", "a": "x\u{0}y"},
                "error": "Traceback: \"boom\"",
                "events": [],
                "serialized": {"k": 1},
            }),
        ));
        assert_eq!(head.kind, OpKind::Post);
        assert_eq!(head.session_name.as_deref(), Some("p"));
        assert_eq!(fields.name.as_deref(), Some("llm"));
        assert_eq!(fields.inputs.unwrap().text, r#"{"a":"x\u0000y","b":"été"}"#);
        assert_eq!(fields.error.unwrap().text, r#""Traceback: \"boom\"""#);
        assert_eq!(fields.events.unwrap().text, "[]");
        assert_eq!(fields.serialized.unwrap().text, r#"{"k":1}"#);
        assert_eq!(fields.outputs, None);
        assert_eq!(fields.extra, None);
        assert_eq!(fields.metadata, None);
        assert!(fields.tokens.is_empty());
        assert_eq!(fields.usage_details, None);
    }

    #[test]
    fn extra_yields_metadata_thread_model_and_provider() {
        let (_, fields) = normalize(op(
            OpKind::Patch,
            json!({
                "extra": {
                    "metadata": {
                        "thread_id": "t-1",
                        "ls_model_name": "gpt-x",
                        "ls_provider": "openai",
                        "n": 3,
                    },
                    "runtime": {"sdk": "langsmith-py"},
                },
            }),
        ));
        let metadata = fields.metadata.unwrap();
        assert_eq!(metadata["thread_id"], "t-1");
        assert_eq!(metadata["n"], "3");
        assert_eq!(fields.thread_id.as_deref(), Some("t-1"));
        assert_eq!(fields.model.as_deref(), Some("gpt-x"));
        assert_eq!(fields.provider.as_deref(), Some("openai"));
        assert!(fields.extra.unwrap().text.contains("langsmith-py"));

        // Without metadata, the index is set (and empty); the model can
        // come from the invocation parameters.
        let (_, fields) = normalize(op(
            OpKind::Patch,
            json!({"extra": {"invocation_params": {"model_name": "m2"}}}),
        ));
        assert_eq!(fields.metadata, Some(std::collections::BTreeMap::default()));
        assert_eq!(fields.thread_id, None);
        assert_eq!(fields.model.as_deref(), Some("m2"));
        assert_eq!(fields.provider, None);
    }

    #[test]
    fn a_patch_with_an_empty_extra_provides_nothing() {
        let before = metrics().ingest_ignored_empty_extras.get();
        let (_, fields) = normalize(op(OpKind::Patch, json!({"extra": {}, "name": "kept"})));
        assert_eq!(fields.extra, None);
        assert_eq!(fields.metadata, None);
        assert_eq!(fields.thread_id, None);
        assert_eq!(fields.model, None);
        assert_eq!(fields.provider, None);
        assert_eq!(fields.name.as_deref(), Some("kept"));
        // Other tests of this process may count too, never fewer than this one.
        assert!(metrics().ingest_ignored_empty_extras.get() > before);
    }

    #[test]
    fn a_post_with_an_empty_extra_stays_a_value() {
        let (_, fields) = normalize(op(OpKind::Post, json!({"extra": {}})));
        assert_eq!(fields.extra.unwrap().text, "{}");
        assert_eq!(fields.metadata, Some(std::collections::BTreeMap::default()));
    }

    #[test]
    fn a_patch_keeps_every_other_empty_value() {
        let (_, fields) = normalize(op(
            OpKind::Patch,
            json!({"extra": {"metadata": {}}, "outputs": {}, "events": [], "tags": []}),
        ));
        assert_eq!(fields.extra.unwrap().text, r#"{"metadata":{}}"#);
        assert_eq!(fields.metadata, Some(std::collections::BTreeMap::default()));
        assert_eq!(fields.outputs.unwrap().text, "{}");
        assert_eq!(fields.events.unwrap().text, "[]");
        assert_eq!(fields.tags, Some(Vec::new()));
    }

    #[test]
    fn rules_before_five_keep_a_patchs_empty_extra() {
        let body = json!({"extra": {}});
        let (_, fields) = crate::json::with_mapping_rules(EMPTY_EXTRA_RULES - 1, || {
            normalize(op(OpKind::Patch, body.clone()))
        });
        assert_eq!(fields.extra.unwrap().text, "{}");
        assert_eq!(fields.metadata, Some(std::collections::BTreeMap::default()));
        let (_, fields) = crate::json::with_mapping_rules(EMPTY_EXTRA_RULES, || {
            normalize(op(OpKind::Patch, body))
        });
        assert_eq!(fields.extra, None);
    }

    #[test]
    fn usage_comes_from_outputs_or_extra() {
        let (_, fields) = normalize(op(
            OpKind::Patch,
            json!({
                "end_time": "2026-10-27T17:44:25Z",
                "outputs": {"usage_metadata": {
                    "input_tokens": 10, "output_tokens": 3,
                    "input_token_details": {"cache_read": 2},
                    "total_cost": 0.5,
                }},
            }),
        ));
        assert_eq!(fields.tokens.prompt_tokens, Some(10));
        assert_eq!(fields.tokens.total_tokens, Some(13));
        assert_eq!(fields.cost.total_cost, Usd::from_dollars(0.5));
        assert!(
            fields
                .usage_details
                .unwrap()
                .contains(r#""input_token_details":{"cache_read":2}"#)
        );
        assert!(fields.end_time.is_some());
    }

    #[test]
    fn the_first_new_token_event_sets_the_first_token_time() {
        let (_, fields) = normalize(op(
            OpKind::Patch,
            json!({"events": [
                {"name": "start", "time": "2026-10-27T17:44:20Z"},
                {"name": "new_token", "time": "2026-10-27T17:44:22Z"},
                {"name": "new_token", "time": 1_793_123_061_000_i64},
                {"name": "new_token", "time": "garbage"},
                "not an object",
            ]}),
        ));
        assert_eq!(
            fields.first_token_time.unwrap().to_string(),
            "2026-10-27T17:44:21.000000Z"
        );
        let (_, fields) = normalize(op(OpKind::Patch, json!({"events": [{"name": "end"}]})));
        assert_eq!(fields.first_token_time, None);
    }

    #[test]
    fn the_run_type_example_and_tags_carry_over() {
        let example = "01a17e76-9c64-738e-9cc4-e33934b7a2de";
        let (_, fields) = normalize(op(
            OpKind::Post,
            json!({
                "run_type": "retriever",
                "reference_example_id": example,
                "tags": ["a", "b"],
                "end_time": "2026-10-27T17:44:25Z",
            }),
        ));
        assert_eq!(fields.run_type, Some(RunType::new("retriever".to_owned())));
        assert_eq!(fields.reference_example_id, Some(example.parse().unwrap()));
        assert_eq!(fields.tags, Some(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!(
            fields.end_time,
            Some(Timestamp::parse("2026-10-27T17:44:25Z").unwrap())
        );
    }
}
