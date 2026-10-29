//! B-2 OTLP attribute fallbacks, malformed neighbors and decoder controls.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use bytes::Bytes;
use orrery_core::run::Payload;
use orrery_core::time::Timestamp;
use orrery_ingest::otlp::{
    json as otlp_json,
    normalize::{NormalizedSpan, normalize},
    proto,
};
use orrery_ingest::testing::otlp::{attributes, request, span};
use proptest::prelude::*;
use prost::Message as _;
use serde_json::{Value, json};

fn base(pairs: &[(&str, Value)]) -> proto::Span {
    span(
        [1; 16],
        [2; 8],
        None,
        "span fallback",
        Timestamp::parse("2026-10-28T12:00:00Z").unwrap(),
        None,
        attributes(pairs),
    )
}

fn one(span: proto::Span) -> NormalizedSpan {
    normalize(&request(vec![], vec![span]))
        .pop()
        .unwrap()
        .unwrap()
}

fn payload(payload: Option<&Payload>) -> Value {
    serde_json::from_str(&payload.unwrap().text).unwrap()
}

#[test]
fn acceptance_otlp_names_and_models_skip_invalid_candidates() {
    for invalid in [
        Value::Null,
        json!(""),
        json!(123),
        json!(false),
        json!([]),
        json!({}),
    ] {
        let normalized = one(base(&[
            ("langsmith.trace.name", invalid.clone()),
            ("traceloop.entity.name", json!("entity fallback")),
            ("langsmith.metadata.ls_model_name", invalid),
            ("gen_ai.response.model", json!("response-model")),
            ("gen_ai.request.model", json!("request-model")),
        ]));
        assert_eq!(normalized.fields.name.as_deref(), Some("entity fallback"));
        assert_eq!(normalized.fields.model.as_deref(), Some("response-model"));
    }
    let conflict = one(base(&[
        ("langsmith.trace.name", json!("ls")),
        ("traceloop.entity.name", json!("lower")),
        ("langsmith.metadata.ls_model_name", json!("ls-model")),
        ("gen_ai.response.model", json!("lower-model")),
    ]));
    assert_eq!(conflict.fields.name.as_deref(), Some("ls"));
    assert_eq!(conflict.fields.model.as_deref(), Some("ls-model"));
    let mut child = base(&[("langfuse.trace.name", json!("root only"))]);
    child.parent_span_id = Bytes::from_static(&[3; 8]);
    assert_eq!(one(child).fields.name.as_deref(), Some("span fallback"));
    assert_eq!(one(base(&[])).fields.model, None);
}

#[test]
fn acceptance_otlp_run_type_precedence_resists_wrong_types() {
    for invalid in [json!(""), Value::Null, json!(false), json!(17), json!([])] {
        let normalized = one(base(&[
            ("langsmith.span.kind", invalid.clone()),
            ("openinference.span.kind", invalid),
            ("gen_ai.operation.name", json!("embeddings")),
        ]));
        assert_eq!(
            normalized.fields.run_type.as_ref().unwrap().as_str(),
            "embedding"
        );
    }
    let conflict = one(base(&[
        ("langsmith.span.kind", json!("custom-kind")),
        ("openinference.span.kind", json!("AGENT")),
        ("gen_ai.operation.name", json!("chat")),
    ]));
    assert_eq!(
        conflict.fields.run_type.as_ref().unwrap().as_str(),
        "custom-kind"
    );
    assert!(
        conflict
            .fields
            .metadata
            .as_ref()
            .is_none_or(|m| !m.contains_key("ls_agent"))
    );
    let unknown = one(base(&[(
        "gen_ai.operation.name",
        json!("not-a-known-operation"),
    )]));
    assert_eq!(unknown.fields.run_type.as_ref().unwrap().as_str(), "chain");
}

#[test]
fn acceptance_otlp_payload_precedence_preserves_unparseable_text() {
    for (field, fallback, wrapper) in [
        ("input.value", "gen_ai.prompt", "input"),
        ("output.value", "gen_ai.completion", "output"),
    ] {
        let mime = if field == "input.value" {
            "input.mime_type"
        } else {
            "output.mime_type"
        };
        let choose = |n: NormalizedSpan| {
            if field == "input.value" {
                n.fields.inputs
            } else {
                n.fields.outputs
            }
        };
        let malformed = choose(one(base(&[
            (field, json!("{broken JSON")),
            (mime, json!("application/json")),
            (fallback, json!("must-not-win")),
        ])));
        assert_eq!(
            payload(malformed.as_ref()),
            json!({wrapper: "{broken JSON"})
        );
        for absent in [Value::Null, json!("")] {
            let selected = choose(one(base(&[(field, absent), (fallback, json!("fallback"))])));
            assert_eq!(payload(selected.as_ref()), json!({wrapper: "fallback"}));
        }
        let object = choose(one(base(&[
            (field, json!("{\"a\":1}")),
            (mime, json!("application/json")),
            (fallback, json!("must-not-merge")),
        ])));
        assert_eq!(payload(object.as_ref()), json!({"a": 1}));
        let scalar = choose(one(base(&[
            (field, json!("42")),
            (mime, json!("application/json")),
        ])));
        assert_eq!(payload(scalar.as_ref()), json!({wrapper: 42}));
    }
}

#[test]
fn acceptance_otlp_handled_exceptions_are_not_errors() {
    for code in [0, 1] {
        let mut span = base(&[]);
        span.status = Some(proto::Status {
            code,
            message: Bytes::from_static(b"not an error"),
        });
        span.events.push(proto::Event {
            name: Bytes::from_static(b"exception"),
            attributes: attributes(&[
                ("exception.type", json!("ValueError")),
                ("exception.message", json!("handled")),
            ]),
            ..proto::Event::default()
        });
        let normalized = one(span);
        assert_eq!(normalized.fields.error, None);
        assert_eq!(
            payload(normalized.fields.events.as_ref())[0]["kwargs"]["exception.message"],
            "handled"
        );
    }
    let mut failed = base(&[]);
    failed.status = Some(proto::Status {
        code: 2,
        message: Bytes::new(),
    });
    assert_eq!(payload(one(failed.clone()).fields.error.as_ref()), "error");
    failed.status.as_mut().unwrap().message = Bytes::from_static(b"specific");
    assert_eq!(payload(one(failed).fields.error.as_ref()), "specific");
}

#[test]
fn acceptance_otlp_nanoseconds_are_truncated_without_rounding() {
    let mut source = base(&[]);
    let nanos = source.start_time_unix_nano;
    for remainder in [0, 1, 499, 500, 999] {
        source.start_time_unix_nano = nanos + remainder;
        assert_eq!(
            one(source.clone()).start_time,
            Timestamp::parse("2026-10-28T12:00:00Z").unwrap()
        );
    }
    source.start_time_unix_nano = nanos + 1000;
    assert_eq!(
        one(source).start_time,
        Timestamp::parse("2026-10-28T12:00:00.000001Z").unwrap()
    );
}

#[test]
fn acceptance_otlp_bad_ids_do_not_reject_valid_neighbors() {
    let good = base(&[]);
    let mut spans = vec![good.clone()];
    for length in [0, 7, 9, 15, 17] {
        let mut invalid = good.clone();
        invalid.trace_id = Bytes::from(vec![1; length]);
        spans.push(invalid);
    }
    for length in [0, 7, 9] {
        let mut invalid = good.clone();
        invalid.span_id = Bytes::from(vec![2; length]);
        spans.push(invalid);
    }
    for length in [7, 9] {
        let mut invalid = good.clone();
        invalid.parent_span_id = Bytes::from(vec![3; length]);
        spans.push(invalid);
    }
    let mut zero_trace = good.clone();
    zero_trace.trace_id = Bytes::from_static(&[0; 16]);
    spans.push(zero_trace);
    let mut zero_span = good.clone();
    zero_span.span_id = Bytes::from_static(&[0; 8]);
    spans.push(zero_span);
    let results = normalize(&request(vec![], spans));
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    for error in results.iter().skip(1) {
        assert_eq!(
            error.as_ref().unwrap_err().reason,
            orrery_ingest::RejectReason::InvalidId
        );
    }
    let expected = "02020202-0202-0202-0101-010101010101";
    assert_eq!(results[0].as_ref().unwrap().run_id.to_string(), expected);
    for parent in [Bytes::new(), Bytes::from_static(&[0; 8])] {
        let mut root = good.clone();
        root.parent_span_id = parent;
        assert_eq!(one(root).fields.parent_run_id, None);
    }
}

#[test]
fn acceptance_otlp_json_wrong_types_preserve_valid_scopes() {
    let good = json!({"traceId": "01010101010101010101010101010101", "spanId": "0202020202020202",
        "startTimeUnixNano": "1793188800000000000", "name": "kept"});
    for (field, bad) in [
        ("name", json!(17)),
        ("kind", json!([])),
        ("startTimeUnixNano", json!({})),
    ] {
        let mut invalid = good.clone();
        invalid[field] = bad;
        let body = json!({"resourceSpans": [{"scopeSpans": [{"spans": [invalid, good.clone()]}]}]});
        let decoded = otlp_json::decode(body.to_string().as_bytes()).unwrap();
        assert_eq!(decoded.rejected.iter().map(|r| r.count).sum::<usize>(), 1);
        assert_eq!(decoded.rejected[0].error.field, field);
        let normalized = normalize(&decoded.request);
        assert_eq!(normalized.len(), 1);
        assert_eq!(
            normalized[0].as_ref().unwrap().fields.name.as_deref(),
            Some("kept")
        );
    }
    let valid = json!({"scopeSpans": [{"spans": [good.clone()]}]});
    for invalid in [
        json!({"resource": 17, "scopeSpans": [{"spans": [good.clone()]}]}),
        json!({"scopeSpans": [{"scope": 17, "spans": [good.clone()]}]}),
    ] {
        let body = json!({"resourceSpans": [invalid, valid.clone()]});
        let decoded = otlp_json::decode(body.to_string().as_bytes()).unwrap();
        assert_eq!(decoded.rejected.iter().map(|r| r.count).sum::<usize>(), 1);
        assert_eq!(normalize(&decoded.request).len(), 1);
        assert_eq!(
            normalize(&decoded.request)[0]
                .as_ref()
                .unwrap()
                .fields
                .name
                .as_deref(),
            Some("kept")
        );
    }
}

#[test]
fn acceptance_otlp_valid_utf8_and_invalid_octets_preserve_span_identity() {
    for name in [Bytes::from_static(b"valid"), Bytes::from_static(b"a\xffb")] {
        let mut source = base(&[]);
        source.name = name;
        let normalized = one(source);
        assert_eq!(
            normalized.run_id.to_string(),
            "02020202-0202-0202-0101-010101010101"
        );
        assert!(matches!(
            normalized.fields.name.as_deref(),
            Some("valid" | "a\u{fffd}b")
        ));
    }
    for (text, expected) in [
        (b"valid".as_slice(), "valid"),
        (b"a\xffb".as_slice(), "a\u{fffd}b"),
    ] {
        let mut bytes = br#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"01010101010101010101010101010101","spanId":"0202020202020202","startTimeUnixNano":"1793188800000000000","name":""#.to_vec();
        bytes.extend_from_slice(text);
        bytes.extend_from_slice(br#""}]}]}]}"#);
        let decoded = otlp_json::decode(&bytes).unwrap();
        assert!(decoded.rejected.is_empty());
        assert_eq!(
            normalize(&decoded.request)[0]
                .as_ref()
                .unwrap()
                .fields
                .name
                .as_deref(),
            Some(expected)
        );
    }
}

proptest! {
    #[test]
    fn acceptance_otlp_generated_valid_messages_decode_to_their_values(name in "[a-zA-Z0-9]{0,80}", value in any::<i64>()) {
        let source = base(&[("custom.value", json!(value))]);
        let mut source = proto::Span { name: Bytes::from(name.clone()), ..source };
        source.end_time_unix_nano = source.start_time_unix_nano + 1000;
        let original = request(vec![], vec![source]);
        let bytes = original.encode_to_vec();
        let decoded = proto::ExportTraceServiceRequest::decode(bytes.as_slice()).unwrap();
        prop_assert_eq!(&decoded, &original);
        let normalized = normalize(&decoded);
        prop_assert_eq!(normalized.len(), 1);
        prop_assert_eq!(normalized[0].as_ref().unwrap().fields.name.as_deref(), Some(name.as_str()));
        let attributes: Value = serde_json::from_str(normalized[0].as_ref().unwrap().fields.attributes.as_ref().unwrap()).unwrap();
        prop_assert_eq!(attributes["span"]["custom.value"].as_i64(), Some(value));
    }
}
