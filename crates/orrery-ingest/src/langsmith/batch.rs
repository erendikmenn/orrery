//! Reading `POST /runs/batch` bodies and single-operation bodies
//! (`docs/contracts/langsmith-compat.md` sections 4.5 and 4.6).
//!
//! A batch is `{"post": [...], "patch": [...]}`. The body is repaired
//! once ([`json::repair`]) and split into its operations without building
//! the whole tree, so peak memory follows the largest operation rather
//! than the batch. An element that is not a JSON object is dropped; a
//! body that is not JSON is unreadable (422); one that is JSON but not a
//! batch, or has no operation, is invalid (400).

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::error::{IngestError, RejectReason};
use crate::json;
use crate::langsmith::op::OpKind;

#[derive(Deserialize)]
struct Batch<'a> {
    #[serde(borrow, default)]
    post: Option<&'a RawValue>,
    #[serde(borrow, default)]
    patch: Option<&'a RawValue>,
}

fn whole_body_error(err: &serde_json::Error) -> IngestError {
    if err.is_data() {
        IngestError::Invalid("the body must be {\"post\": [...], \"patch\": [...]}")
    } else {
        IngestError::Unreadable("the body is not JSON")
    }
}

/// One operation of a batch: its kind and its JSON object, or why it is
/// dropped.
pub type BatchOp = (OpKind, Result<Map<String, Value>, RejectReason>);

/// The operations of a batch body, posts first.
pub fn parse_batch(decoded: &[u8]) -> Result<Vec<BatchOp>, IngestError> {
    let text = json::repair(decoded);
    // The operations are found in `located` and read from `text`.
    let located = json::rename_raw_value_keys(&text);
    let batch: Batch<'_> = serde_json::from_str(&located).map_err(|e| whole_body_error(&e))?;
    let mut ops = Vec::new();
    for (kind, list) in [(OpKind::Post, batch.post), (OpKind::Patch, batch.patch)] {
        let Some(list) = list else { continue };
        if list.get() == "null" {
            continue;
        }
        let items: Vec<&RawValue> = serde_json::from_str(list.get())
            .map_err(|_| IngestError::Invalid("post and patch must be arrays of runs"))?;
        for item in items {
            let start = item.get().as_ptr() as usize - located.as_ptr() as usize;
            let item = text
                .get(start..start + item.get().len())
                .unwrap_or_default();
            let op = match json::parse(item.as_bytes()) {
                Ok(Value::Object(map)) => Ok(map),
                Ok(_) => Err(RejectReason::InvalidJson),
                Err(err) => Err(RejectReason::of_json(&err)),
            };
            ops.push((kind, op));
        }
    }
    if ops.is_empty() {
        return Err(IngestError::Invalid("the batch is empty"));
    }
    Ok(ops)
}

/// The operation of a single-operation body (`POST /runs`,
/// `PATCH /runs/{id}`): a JSON object.
pub fn parse_single(decoded: &[u8]) -> Result<Map<String, Value>, IngestError> {
    match json::parse(decoded) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(IngestError::InvalidOperation(
            crate::langsmith::op::OpError::new("body", "must be a JSON object"),
        )),
        Err(json::JsonError::TooDeep) => Err(IngestError::InvalidOperation(
            crate::langsmith::op::OpError::new("body", TOO_DEEP),
        )),
        Err(json::JsonError::Invalid { .. }) => {
            Err(IngestError::Unreadable("the body is not JSON"))
        }
    }
}

/// What is wrong with a body nested deeper than
/// [`orrery_core::json::MAX_DEPTH`] levels.
const TOO_DEEP: &str = "nests arrays and objects deeper than 1,000 levels";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_split_into_operations() {
        let ops = parse_batch(
            br#"{"post": [{"id": "a"}, 5, {"t": "\ud83d"}], "patch": [{"id": "b"}], "other": 1}"#,
        )
        .unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0].0, OpKind::Post);
        assert_eq!(ops[0].1.as_ref().unwrap()["id"], "a");
        assert_eq!(ops[1].1, Err(RejectReason::InvalidJson));
        assert_eq!(ops[2].1.as_ref().unwrap()["t"], "\u{FFFD}");
        assert_eq!(ops[3].0, OpKind::Patch);
        let ops = parse_batch(br#"{"patch": [{"id": "b"}], "post": null}"#).unwrap();
        assert_eq!(ops.len(), 1);
    }

    #[test]
    fn an_operation_keeps_a_key_that_spells_the_raw_value_marker() {
        let body = br#"{"post": [{"id": "a", "inputs": {"$serde_json::private::RawValue": "[1"}},
            {"id": "b", "inputs": {"\u0024serde_json::private::RawValue": 1E003}}]}"#;
        let ops = parse_batch(body).unwrap();
        assert_eq!(ops.len(), 2);
        for (op, value) in ops.iter().zip([r#""[1""#, "1E003"]) {
            let inputs = &op.1.as_ref().unwrap()["inputs"];
            let kept = &inputs["$serde_json::private::RawValue"];
            assert_eq!(kept.to_string(), value);
        }
    }

    #[test]
    fn whole_body_errors_distinguish_unreadable_from_invalid() {
        assert!(matches!(
            parse_batch(b"{nope"),
            Err(IngestError::Unreadable(_))
        ));
        assert!(matches!(parse_batch(b"[]"), Err(IngestError::Invalid(_))));
        assert!(matches!(
            parse_batch(br#"{"post": {}}"#),
            Err(IngestError::Invalid(_))
        ));
        assert!(matches!(
            parse_batch(br#"{"post": [], "patch": []}"#),
            Err(IngestError::Invalid("the batch is empty"))
        ));
        assert!(matches!(parse_batch(b"{}"), Err(IngestError::Invalid(_))));
    }

    fn nested(depth: usize) -> String {
        format!(
            "{{\"id\": \"x\", \"inputs\": {}1{}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        )
    }

    #[test]
    fn deep_operations_parse_and_too_deep_ones_say_so() {
        // Deeper than serde_json's own limit of 128, as orjson and
        // JSON.stringify write them.
        let body = format!("{{\"post\": [{}, {}]}}", nested(300), nested(5_000));
        let ops = parse_batch(body.as_bytes()).unwrap();
        assert!(ops[0].1.as_ref().unwrap()["inputs"].is_array());
        assert_eq!(ops[1].1, Err(RejectReason::TooDeep));
        assert!(parse_single(nested(300).as_bytes()).is_ok());
        match parse_single(nested(5_000).as_bytes()) {
            Err(IngestError::InvalidOperation(err)) => {
                assert_eq!(err.field, "body");
                assert!(err.problem.contains("1,000 levels"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(orrery_core::json::MAX_DEPTH, 1_000, "update TOO_DEEP");
    }

    #[test]
    fn single_bodies_are_objects() {
        assert_eq!(parse_single(br#"{"id": "x"}"#).unwrap()["id"], "x");
        assert!(matches!(
            parse_single(b"[1]"),
            Err(IngestError::InvalidOperation(_))
        ));
        assert!(matches!(
            parse_single(b"{"),
            Err(IngestError::Unreadable(_))
        ));
    }
}
