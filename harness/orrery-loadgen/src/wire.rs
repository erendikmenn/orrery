//! Independent producers from the public wire contracts; no orrery crates.
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use clap::ValueEnum;
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value::Value as AttributeValue},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Span},
};
use prost::Message;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Single,
    Batch,
    Multipart,
    OtlpJson,
    OtlpProtobuf,
    Mixed,
}

impl Kind {
    pub fn for_sequence(self, sequence: u64) -> Self {
        if self != Self::Mixed {
            return self;
        }
        match sequence % 5 {
            0 => Self::Single,
            1 => Self::Batch,
            2 => Self::Multipart,
            3 => Self::OtlpJson,
            _ => Self::OtlpProtobuf,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Generator {
    pub seed: u64,
    pub base_time_us: i64,
    pub batch_size: u32,
    pub payload_bytes: usize,
    pub project: String,
}

#[derive(Debug, Serialize)]
pub struct Operation {
    #[serde(rename = "operation_id")]
    pub id: String,
    pub kind: &'static str,
    pub run: String,
    pub trace: String,
    pub span: Option<String>,
    /// Hashes of JSON-serialized fields, not the future oracle canonicalizer.
    pub fields: Value,
}

pub struct WireRequest {
    pub kind: Kind,
    pub path: &'static str,
    pub content_type: String,
    pub body: Vec<u8>,
    pub ops: Vec<Operation>,
}

fn identity(seed: u64, sequence: u64, index: u32) -> Uuid {
    let mut h = blake3::Hasher::new();
    h.update(b"orrery-loadgen-v1");
    h.update(&seed.to_be_bytes());
    h.update(&sequence.to_be_bytes());
    h.update(&index.to_be_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(h.finalize().as_bytes()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

fn fields(value: &Value) -> Result<Value> {
    let mut result = serde_json::Map::new();
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            let hash = blake3::hash(&serde_json::to_vec(value)?);
            result.insert(
                key.clone(),
                if value.is_null() {
                    Value::Null
                } else {
                    json!(format!("json-blake3:{hash}"))
                },
            );
        }
    }
    Ok(Value::Object(result))
}

impl Generator {
    pub fn build(&self, requested: Kind, sequence: u64) -> Result<WireRequest> {
        let kind = requested.for_sequence(sequence);
        let count = self.validate(kind)?;
        let time_us = self
            .base_time_us
            .checked_add(i64::try_from(sequence)?)
            .context("timestamp overflow")?;
        let time =
            DateTime::<Utc>::from_timestamp_micros(time_us).context("invalid base timestamp")?;
        let nanos = u64::try_from(time_us)?
            .checked_mul(1000)
            .context("OTLP timestamp overflow")?;
        let end_nanos = nanos
            .checked_add(1000)
            .context("OTLP end timestamp overflow")?;
        let mut operations = Vec::new();
        let mut runs = Vec::new();
        let mut spans = Vec::new();
        let mut json_spans = Vec::new();
        for index in 0..count {
            let id = identity(self.seed, sequence, index);
            let run = json!({
                "id": id.to_string(), "trace_id": id.to_string(),
                "dotted_order": format!("{}{id}", time.format("%Y%m%dT%H%M%S%6fZ")),
                "name": "campaign-load", "run_type": "chain", "session_name": self.project,
                "start_time": time.to_rfc3339(), "end_time": time.to_rfc3339(),
                "inputs": {"payload": "x".repeat(self.payload_bytes)},
                "outputs": {"sequence": sequence, "index": index},
                "tags": ["campaign-loadgen"],
            });
            let otlp = matches!(kind, Kind::OtlpJson | Kind::OtlpProtobuf);
            // The first eight bytes are the span id; the contract's concatenation
            // mapping then gives the same run UUID as the generated trace UUID.
            let span_bytes: Vec<u8> = id.as_bytes().iter().take(8).copied().collect();
            let span_hex = id.simple().to_string().chars().take(16).collect::<String>();
            let attrs = vec![
                KeyValue {
                    key_strindex: 0,
                    key: "langsmith.trace.session_name".into(),
                    value: Some(AnyValue {
                        value: Some(AttributeValue::StringValue(self.project.clone())),
                    }),
                },
                KeyValue {
                    key_strindex: 0,
                    key: "campaign.payload".into(),
                    value: Some(AnyValue {
                        value: Some(AttributeValue::StringValue("x".repeat(self.payload_bytes))),
                    }),
                },
            ];
            let json_span = json!({"traceId": id.simple().to_string(), "spanId": span_hex,
            "name": "campaign-load", "kind": 1,
            "startTimeUnixNano": nanos.to_string(), "endTimeUnixNano": end_nanos.to_string(),
            "attributes": [
                {"key": "langsmith.trace.session_name", "value": {"stringValue": self.project}},
                {"key": "campaign.payload", "value": {"stringValue": "x".repeat(self.payload_bytes)}}
            ]});
            operations.push(Operation {
                id: format!("lg-{:016x}-{sequence}-{index}", self.seed),
                kind: if otlp { "span" } else { "post" },
                run: id.to_string(),
                trace: id.to_string(),
                span: otlp.then_some(span_hex),
                fields: fields(if otlp { &json_span } else { &run })?,
            });
            if otlp {
                spans.push(Span {
                    trace_id: id.as_bytes().to_vec(),
                    span_id: span_bytes,
                    name: "campaign-load".into(),
                    kind: 1,
                    start_time_unix_nano: nanos,
                    end_time_unix_nano: end_nanos,
                    attributes: attrs,
                    ..Span::default()
                });
                json_spans.push(json_span);
            } else {
                runs.push(run);
            }
        }
        let mut request = self.encode(kind, sequence, runs, spans, &json_spans)?;
        request.ops = operations;
        Ok(request)
    }

    fn validate(&self, kind: Kind) -> Result<u32> {
        ensure!(
            self.batch_size > 0 && self.batch_size <= 100_000,
            "batch size must be 1..100000"
        );
        ensure!(
            self.payload_bytes <= 16 * 1024 * 1024,
            "payload exceeds 16 MiB harness limit"
        );
        ensure!(
            !self.project.is_empty() && self.project.len() <= 1024 && !self.project.contains('\0'),
            "project must be 1..1024 bytes without NUL"
        );
        let count = if kind == Kind::Single {
            1
        } else {
            self.batch_size
        };
        ensure!(
            u64::from(count) * (u64::try_from(self.payload_bytes)? + 4096) <= 64 * 1024 * 1024,
            "request exceeds 64 MiB harness budget"
        );
        Ok(count)
    }

    fn encode(
        &self,
        kind: Kind,
        sequence: u64,
        runs: Vec<Value>,
        spans: Vec<Span>,
        json_spans: &[Value],
    ) -> Result<WireRequest> {
        let (path, content_type, body) = match kind {
            Kind::Single => (
                "/langsmith/runs",
                "application/json".into(),
                serde_json::to_vec(runs.first().context("missing run")?)?,
            ),
            Kind::Batch => (
                "/langsmith/runs/batch",
                "application/json".into(),
                serde_json::to_vec(&json!({"post": runs, "patch": []}))?,
            ),
            Kind::Multipart => {
                let boundary = format!("orrery-{:016x}-{sequence}", self.seed);
                let mut body = Vec::new();
                for mut run in runs {
                    let id = run
                        .get("id")
                        .and_then(Value::as_str)
                        .context("missing id")?
                        .to_owned();
                    let object = run.as_object_mut().context("run must be an object")?;
                    let inputs = object.remove("inputs").context("missing inputs")?;
                    let outputs = object.remove("outputs").context("missing outputs")?;
                    for (name, value) in [
                        (format!("post.{id}"), run),
                        (format!("post.{id}.inputs"), inputs),
                        (format!("post.{id}.outputs"), outputs),
                    ] {
                        let bytes = serde_json::to_vec(&value)?;
                        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", bytes.len()).as_bytes());
                        body.extend_from_slice(&bytes);
                        body.extend_from_slice(b"\r\n");
                    }
                }
                body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                (
                    "/langsmith/runs/multipart",
                    format!("multipart/form-data; boundary={boundary}"),
                    body,
                )
            }
            Kind::OtlpJson => (
                "/v1/traces",
                "application/json".into(),
                serde_json::to_vec(
                    &json!({"resourceSpans": [{"scopeSpans": [{"spans": json_spans}]}]}),
                )?,
            ),
            Kind::OtlpProtobuf => {
                let request = ExportTraceServiceRequest {
                    resource_spans: vec![ResourceSpans {
                        resource: Some(Resource::default()),
                        scope_spans: vec![ScopeSpans {
                            spans,
                            ..ScopeSpans::default()
                        }],
                        ..ResourceSpans::default()
                    }],
                };
                (
                    "/v1/traces",
                    "application/x-protobuf".into(),
                    request.encode_to_vec(),
                )
            }
            Kind::Mixed => anyhow::bail!("mixed kind must be resolved"),
        };
        Ok(WireRequest {
            kind,
            path,
            content_type,
            body,
            ops: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generator() -> Generator {
        Generator {
            seed: 7,
            base_time_us: 1_793_232_000_123_456,
            batch_size: 2,
            payload_bytes: 13,
            project: "campaign".into(),
        }
    }

    #[test]
    fn rejects_extreme_timestamps_and_sizes_without_panicking() {
        let generator = generator();
        assert!(
            Generator {
                base_time_us: 18_446_744_073_709_551,
                ..generator.clone()
            }
            .build(Kind::OtlpProtobuf, 0)
            .is_err()
        );
        assert!(
            Generator {
                batch_size: 100_000,
                payload_bytes: 1024,
                ..generator.clone()
            }
            .build(Kind::Batch, 0)
            .is_err()
        );
        assert!(
            Generator {
                project: "x".repeat(1025),
                ..generator.clone()
            }
            .build(Kind::Single, 0)
            .is_err()
        );
        assert!(generator.build(Kind::Single, u64::MAX).is_err());
    }

    #[test]
    fn deterministic_across_protocols_and_seed_sensitive() {
        let generator = generator();
        for kind in [
            Kind::Single,
            Kind::Batch,
            Kind::Multipart,
            Kind::OtlpJson,
            Kind::OtlpProtobuf,
        ] {
            let a = generator.build(kind, 42).unwrap();
            let b = generator.build(kind, 42).unwrap();
            assert_eq!(a.body, b.body);
            assert_ne!(a.body, generator.build(kind, 43).unwrap().body);
            assert_eq!(
                a.ops[0].run,
                generator.build(Kind::Single, 42).unwrap().ops[0].run
            );
            assert_ne!(
                a.body,
                Generator {
                    seed: 8,
                    ..generator.clone()
                }
                .build(kind, 42)
                .unwrap()
                .body
            );
        }
    }

    #[test]
    fn protobuf_and_json_have_matching_wire_fields() {
        let generator = generator();
        let protobuf = generator.build(Kind::OtlpProtobuf, 0).unwrap();
        let decoded = ExportTraceServiceRequest::decode(protobuf.body.as_slice()).unwrap();
        let json: Value =
            serde_json::from_slice(&generator.build(Kind::OtlpJson, 0).unwrap().body).unwrap();
        let spans = &decoded.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 2);
        for (index, span) in spans.iter().enumerate() {
            let wire = &json["resourceSpans"][0]["scopeSpans"][0]["spans"][index];
            assert_eq!(
                Uuid::from_slice(&span.trace_id)
                    .unwrap()
                    .simple()
                    .to_string(),
                wire["traceId"]
            );
            assert_eq!(
                span.start_time_unix_nano.to_string(),
                wire["startTimeUnixNano"]
            );
            assert_eq!(span.end_time_unix_nano.to_string(), wire["endTimeUnixNano"]);
            assert_eq!(span.name, wire["name"]);
            assert_eq!(span.span_id.len(), 8);
        }
    }

    #[test]
    fn multipart_has_split_fields_lengths_and_final_boundary() {
        let wire = generator().build(Kind::Multipart, 0).unwrap();
        let body = String::from_utf8(wire.body).unwrap();
        assert!(body.ends_with("--orrery-0000000000000007-0--\r\n"));
        assert_eq!(body.matches("Content-Disposition:").count(), 6);
        for part in body.split("--orrery-0000000000000007-0\r\n").skip(1) {
            let (headers, tail) = part.split_once("\r\n\r\n").unwrap();
            let length: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            let value: Value = serde_json::from_str(tail.get(..length).unwrap()).unwrap();
            if headers.contains(".inputs\"") {
                assert_eq!(value["payload"], "xxxxxxxxxxxxx");
            }
            if value.get("id").is_some() {
                assert!(value.get("inputs").is_none());
                assert!(value.get("outputs").is_none());
                assert!(
                    value["dotted_order"]
                        .as_str()
                        .unwrap()
                        .starts_with("20261029T000000123456Z")
                );
            }
        }
    }
}
