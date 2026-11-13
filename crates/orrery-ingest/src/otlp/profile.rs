//! Producer profiles (`docs/contracts/data-model.md` section 4.2 rule 7 and
//! section 9; mapping rules [`super::PRODUCER_PROFILE_RULES`] on, ADR 0037).
//!
//! Some exporters report a model call without naming it as one: Claude Code's
//! `claude_code.llm_request` and Codex's `handle_responses` send no
//! `gen_ai.operation.name`, and Claude Code names its tokens in its own
//! attributes. A row of [`ROWS`] recognizes one producer's model calls by one
//! key, which decides both the run type and how its tokens are read. A row is
//! added only from a captured export that shows the span's nesting: usage or a
//! model name alone never makes a model call, because a wrapper can carry both
//! above a child that reports the same tokens, and ingest cannot see a span's
//! children.

use orrery_core::time::Timestamp;
use orrery_core::usage::ProfileCounts;
use serde_json::Value as Json;

use super::value::Attributes;

/// A producer whose model calls a row recognizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Producer {
    /// Claude Code's native export.
    ClaudeCode,
    /// Codex's native export.
    Codex,
}

/// How a row recognizes its producer's model calls.
enum Key {
    /// The span's instrumentation scope is `scope` and its string attribute
    /// `attribute` is `value`.
    ScopeAndText {
        scope: &'static str,
        attribute: &'static str,
        value: &'static str,
    },
    /// The span attribute holds a count.
    Count(&'static str),
}

struct Row {
    producer: Producer,
    key: Key,
}

/// The producer table, in order; the first row that matches wins.
const ROWS: &[Row] = &[
    Row {
        producer: Producer::ClaudeCode,
        key: Key::ScopeAndText {
            scope: "com.anthropic.claude_code.tracing",
            attribute: "span.type",
            value: "llm_request",
        },
    },
    Row {
        producer: Producer::Codex,
        key: Key::Count("codex.usage.total_tokens"),
    },
];

/// Claude Code's input tokens without the cache, then its cache reads and
/// cache writes: its input is their sum.
const CLAUDE_INPUT_PARTS: [&str; 3] =
    ["input_tokens", "cache_read_tokens", "cache_creation_tokens"];
/// Claude Code's output tokens.
const CLAUDE_OUTPUT: &str = "output_tokens";
/// Claude Code's time to the first token, in milliseconds.
const CLAUDE_FIRST_TOKEN_MS: &str = "ttft_ms";
/// Codex's reasoning tokens.
const CODEX_REASONING: &str = "codex.usage.reasoning_output_tokens";

/// Whether the rules in force apply the producer profiles.
pub(crate) fn producer_profile_rules() -> bool {
    crate::json::mapping_rules() >= super::PRODUCER_PROFILE_RULES
}

/// A count under the rules in force.
fn count(value: Option<&Json>) -> Option<u64> {
    crate::json::count_policy().otel(value)
}

/// The producer whose row the span of `scope` with `attributes` matches,
/// under the rules in force.
pub(crate) fn producer(scope: &str, attributes: &Attributes) -> Option<Producer> {
    if !producer_profile_rules() {
        return None;
    }
    ROWS.iter()
        .find(|row| match row.key {
            Key::ScopeAndText {
                scope: name,
                attribute,
                value,
            } => scope == name && attributes.str(attribute) == Some(value),
            Key::Count(attribute) => count(attributes.get(attribute)).is_some(),
        })
        .map(|row| row.producer)
}

/// The counts a producer's profile supplies, each used only where the
/// standard names give none.
pub(crate) fn counts(producer: Option<Producer>, attributes: &Attributes) -> ProfileCounts {
    match producer {
        Some(Producer::ClaudeCode) => {
            let [input, cache_read, cache_creation] =
                CLAUDE_INPUT_PARTS.map(|name| count(attributes.get(name)));
            // The producer sends a cache count of 0 as 0, so an absent part is
            // unknown: the sum needs all three, and an overflow leaves it absent.
            let sum = match (input, cache_read, cache_creation) {
                (Some(input), Some(read), Some(write)) => input
                    .checked_add(read)
                    .and_then(|sum| sum.checked_add(write)),
                _ => None,
            };
            ProfileCounts {
                input: sum,
                output: count(attributes.get(CLAUDE_OUTPUT)),
                cache_read,
                cache_creation,
                reasoning: None,
            }
        }
        Some(Producer::Codex) => ProfileCounts {
            reasoning: count(attributes.get(CODEX_REASONING)),
            ..ProfileCounts::default()
        },
        None => ProfileCounts::default(),
    }
}

/// The first-token time a producer's profile supplies: on Claude Code's model
/// calls, the start plus `ttft_ms` milliseconds.
pub(crate) fn first_token_time(
    producer: Option<Producer>,
    attributes: &Attributes,
    start_time: Timestamp,
) -> Option<Timestamp> {
    if producer != Some(Producer::ClaudeCode) {
        return None;
    }
    let milliseconds = attributes
        .get(CLAUDE_FIRST_TOKEN_MS)
        .and_then(Json::as_f64)
        .filter(|ms| ms.is_finite() && *ms >= 0.0 && *ms < 1e12)?;
    let micros = if super::normalize::decimal_delay_rules() {
        super::normalize::delay_micros(milliseconds, 3)
    } else {
        // Rules 7, kept for replay: binary64 arithmetic, truncated.
        #[allow(clippy::cast_possible_truncation)]
        let micros = (milliseconds * 1e3) as i64;
        micros
    };
    Some(start_time.saturating_add_micros(micros))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use orrery_core::time::Timestamp;
    use orrery_core::usage::TokenUsage;
    use serde_json::{Value as Json, json};

    use crate::otlp::normalize::{NormalizedSpan, normalize};
    use crate::otlp::proto::{
        AnyValue, ExportTraceServiceRequest, InstrumentationScope, KeyValue, ResourceSpans,
        ScopeSpans, Span, Status, Value,
    };

    const CLAUDE_SCOPE: &str = "com.anthropic.claude_code.tracing";
    const TRACE: [u8; 16] = [0xd1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    const START: u64 = 1_793_000_000_000_000_000;
    const END: u64 = 1_793_000_002_000_000_000;

    fn kv(key: &str, value: &Json) -> KeyValue {
        let value = match value {
            Json::String(text) => Value::StringValue(Bytes::from(text.clone())),
            Json::Bool(flag) => Value::BoolValue(*flag),
            Json::Number(n) if n.is_i64() => Value::IntValue(n.as_i64().unwrap()),
            Json::Number(n) => Value::DoubleValue(n.as_f64().unwrap()),
            _ => panic!("test attributes are scalars"),
        };
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue { value: Some(value) }),
        }
    }

    /// A span `id` under `parent` with `attributes`.
    fn span(id: u8, parent: Option<u8>, name: &str, attributes: &[(&str, Json)]) -> Span {
        Span {
            trace_id: Bytes::copy_from_slice(&TRACE),
            span_id: Bytes::copy_from_slice(&[id, 1, 2, 3, 4, 5, 6, 7]),
            parent_span_id: parent.map_or_else(Bytes::new, |p| {
                Bytes::copy_from_slice(&[p, 1, 2, 3, 4, 5, 6, 7])
            }),
            name: Bytes::from(name.to_owned()),
            kind: 1,
            start_time_unix_nano: START,
            end_time_unix_nano: END,
            attributes: attributes.iter().map(|(k, v)| kv(k, v)).collect(),
            ..Span::default()
        }
    }

    /// `spans` normalized under one scope named `scope`.
    fn under(scope: &str, spans: Vec<Span>) -> Vec<NormalizedSpan> {
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: None,
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: Bytes::from(scope.to_owned()),
                        ..InstrumentationScope::default()
                    }),
                    spans,
                }],
            }],
        };
        normalize(&request)
            .into_iter()
            .map(|span| span.unwrap())
            .collect()
    }

    fn one(scope: &str, attributes: &[(&str, Json)]) -> NormalizedSpan {
        under(scope, vec![span(1, None, "call", attributes)]).remove(0)
    }

    fn run_type(span: &NormalizedSpan) -> &str {
        span.fields.run_type.as_ref().unwrap().as_str()
    }

    fn details(span: &NormalizedSpan) -> Json {
        span.fields
            .usage_details
            .as_deref()
            .map_or(Json::Null, |text| serde_json::from_str(text).unwrap())
    }

    /// The trace's token total: what the rollups sum, model runs only.
    fn trace_total(spans: &[NormalizedSpan]) -> u64 {
        spans
            .iter()
            .filter(|span| {
                span.fields
                    .run_type
                    .as_ref()
                    .unwrap()
                    .counts_toward_totals()
            })
            .filter_map(|span| span.fields.tokens.total_tokens)
            .sum()
    }

    /// A Claude Code model call, with `changes` replacing its attributes
    /// (a null value removes one).
    fn claude(changes: &[(&'static str, Json)]) -> Vec<(&'static str, Json)> {
        let mut attributes = vec![
            ("span.type", json!("llm_request")),
            ("gen_ai.system", json!("anthropic")),
            ("gen_ai.request.model", json!("claude-haiku-5-5")),
            ("input_tokens", json!(4)),
            ("output_tokens", json!(300)),
            ("cache_read_tokens", json!(3_484)),
            ("cache_creation_tokens", json!(9_325)),
            ("ttft_ms", json!(662)),
        ];
        for (key, value) in changes {
            attributes.retain(|(name, _)| name != key);
            if !value.is_null() {
                attributes.push((key, value.clone()));
            }
        }
        attributes
    }

    #[test]
    fn a_claude_code_call_sums_its_input_and_counts_once() {
        let call = one(CLAUDE_SCOPE, &claude(&[]));
        assert_eq!(run_type(&call), "llm");
        assert_eq!(
            call.fields.tokens,
            TokenUsage {
                prompt_tokens: Some(12_813),
                completion_tokens: Some(300),
                total_tokens: Some(13_113),
            }
        );
        assert_eq!(
            details(&call),
            json!({
                "input_tokens": 12_813,
                "output_tokens": 300,
                "total_tokens": 13_113,
                "input_token_details": {"cache_read": 3_484, "cache_creation": 9_325},
            })
        );
        assert_eq!(
            call.fields.first_token_time,
            Some(call.start_time.saturating_add_micros(662_000))
        );
        assert_eq!(call.fields.model.as_deref(), Some("claude-haiku-5-5"));
    }

    /// Mapping rules 8 read `ttft_ms` as the decimal it spells: 32.3 ms is
    /// 32,300 µs, where binary64 arithmetic (rules 7, kept for replay) gives
    /// 32,299.
    #[test]
    fn ttft_ms_is_the_decimal_it_spells_from_rules_8() {
        let call = |ms: Json| {
            let call = one(CLAUDE_SCOPE, &claude(&[("ttft_ms", ms)]));
            call.fields
                .first_token_time
                .map(|time| time.micros_since(call.start_time))
        };
        assert_eq!(call(json!(32.3)), Some(32_300));
        assert_eq!(call(json!(662)), Some(662_000));
        assert_eq!(
            crate::json::with_mapping_rules(7, || call(json!(32.3))),
            Some(32_299)
        );
    }

    /// Data-model 4.1: `ttft_ms` ranks last, so Langfuse's completion time,
    /// `gen_ai.response.time_to_first_chunk` and the AI SDK's milliseconds
    /// each win over it on a Claude Code call.
    #[test]
    fn a_standard_first_token_source_wins_over_ttft_ms() {
        let start = Timestamp::from_unix_nanos(START);
        let langfuse = start.saturating_add_micros(77_000);
        for (name, value, expected) in [
            (
                "langfuse.observation.completion_start_time",
                json!(langfuse.to_rfc3339()),
                langfuse,
            ),
            (
                "gen_ai.response.time_to_first_chunk",
                json!(0.25),
                start.saturating_add_micros(250_000),
            ),
            (
                "ai.response.msToFirstChunk",
                json!(125),
                start.saturating_add_micros(125_000),
            ),
        ] {
            let call = one(CLAUDE_SCOPE, &claude(&[(name, value)]));
            assert_eq!(run_type(&call), "llm", "{name}");
            assert_eq!(call.fields.first_token_time, Some(expected), "{name}");
        }
    }

    #[test]
    fn a_missing_or_invalid_claude_part_leaves_the_input_unknown() {
        for (part, value) in [
            ("input_tokens", Json::Null),
            ("cache_read_tokens", Json::Null),
            ("cache_creation_tokens", json!(-1)),
            ("cache_read_tokens", json!(1.5)),
            ("cache_creation_tokens", json!("9325")),
        ] {
            let call = one(CLAUDE_SCOPE, &claude(&[(part, value.clone())]));
            assert_eq!(run_type(&call), "llm");
            assert_eq!(call.fields.tokens.prompt_tokens, None, "{part}={value}");
            assert_eq!(call.fields.tokens.total_tokens, None, "{part}={value}");
            // The valid counts remain.
            assert_eq!(call.fields.tokens.completion_tokens, Some(300));
            let input = &details(&call)["input_token_details"];
            if part != "cache_read_tokens" {
                assert_eq!(input["cache_read"], 3_484, "{part}={value}");
            }
            if part != "cache_creation_tokens" {
                assert_eq!(input["cache_creation"], 9_325, "{part}={value}");
            }
        }
        // An explicit 0 is a count.
        let call = one(CLAUDE_SCOPE, &claude(&[("cache_read_tokens", json!(0))]));
        assert_eq!(call.fields.tokens.prompt_tokens, Some(9_329));
    }

    #[test]
    fn an_overflowing_claude_sum_leaves_the_input_unknown() {
        let call = one(
            CLAUDE_SCOPE,
            &claude(&[
                ("input_tokens", json!(i64::MAX)),
                ("cache_read_tokens", json!(i64::MAX)),
                ("cache_creation_tokens", json!(i64::MAX)),
            ]),
        );
        assert_eq!(run_type(&call), "llm");
        assert_eq!(call.fields.tokens.prompt_tokens, None);
        assert_eq!(call.fields.tokens.completion_tokens, Some(300));
        assert_eq!(
            details(&call)["input_token_details"]["cache_read"],
            json!(i64::MAX)
        );
    }

    #[test]
    fn a_failed_claude_request_is_a_model_run_without_tokens() {
        let mut failed = span(
            1,
            None,
            "claude_code.llm_request",
            &[
                ("span.type", json!("llm_request")),
                ("gen_ai.request.model", json!("claude-haiku-5-5")),
                ("success", json!(false)),
                ("status_code", json!(529)),
                ("error", json!("overloaded")),
            ],
        );
        failed.status = Some(Status {
            code: 2,
            message: Bytes::from_static(b"overloaded"),
        });
        let call = under(CLAUDE_SCOPE, vec![failed]).remove(0);
        assert_eq!(run_type(&call), "llm");
        assert!(call.fields.tokens.is_empty());
        assert_eq!(call.fields.usage_details, None);
        assert!(call.fields.error.is_some());
    }

    #[test]
    fn the_claude_key_needs_its_scope_and_the_profile_needs_no_type() {
        // `span.type` is a generic name: in another scope nothing changes.
        for scope in ["claude_code", "", "com.example.tracing"] {
            let other = one(scope, &claude(&[]));
            assert_eq!(run_type(&other), "chain", "{scope}");
            assert!(other.fields.tokens.is_empty(), "{scope}");
            assert_eq!(other.fields.first_token_time, None);
        }
        let other = one(
            CLAUDE_SCOPE,
            &[("span.type", json!("tool")), ("input_tokens", json!(3))],
        );
        assert_eq!(run_type(&other), "chain");
        assert!(other.fields.tokens.is_empty());

        // A version that names the operation keeps its tokens: the profile
        // applies whichever rule typed the span.
        let named = one(
            CLAUDE_SCOPE,
            &claude(&[("gen_ai.operation.name", json!("chat"))]),
        );
        assert_eq!(run_type(&named), "llm");
        assert_eq!(named.fields.tokens.prompt_tokens, Some(12_813));
        // An earlier rule wins the type: the row retires itself.
        let agent = one(
            CLAUDE_SCOPE,
            &claude(&[("gen_ai.operation.name", json!("invoke_agent"))]),
        );
        assert_eq!(run_type(&agent), "chain");
        // A standard name wins over the profile's.
        let standard = one(
            CLAUDE_SCOPE,
            &claude(&[("gen_ai.usage.input_tokens", json!(7))]),
        );
        assert_eq!(standard.fields.tokens.prompt_tokens, Some(7));
    }

    #[test]
    fn a_codex_call_is_its_usage_span_and_reads_its_reasoning() {
        let codex = |extra: &[(&str, Json)]| {
            let mut attributes = vec![
                ("gen_ai.usage.input_tokens", json!(18_106)),
                ("gen_ai.usage.output_tokens", json!(129)),
                ("gen_ai.usage.cache_read.input_tokens", json!(17_152)),
                ("codex.usage.reasoning_output_tokens", json!(108)),
            ];
            attributes.extend(extra.iter().cloned());
            one("codex_exec", &attributes)
        };
        let call = codex(&[("codex.usage.total_tokens", json!(18_235))]);
        assert_eq!(run_type(&call), "llm");
        assert_eq!(call.fields.tokens.total_tokens, Some(18_235));
        assert_eq!(
            details(&call)["output_token_details"],
            json!({"reasoning": 108})
        );
        assert_eq!(call.fields.model, None);
        // Without a count under the key, the same usage is a chain's, as in
        // rules 6, and the reasoning name is not read.
        for missing in [
            vec![],
            vec![("codex.usage.total_tokens", json!(-1))],
            vec![("codex.usage.total_tokens", json!("18235"))],
        ] {
            let other = codex(&missing);
            assert_eq!(run_type(&other), "chain");
            assert_eq!(other.fields.tokens.prompt_tokens, Some(18_106));
            assert!(details(&other).get("output_token_details").is_none());
        }
        // A standard reasoning name wins.
        let standard = codex(&[
            ("codex.usage.total_tokens", json!(18_235)),
            ("gen_ai.usage.reasoning.output_tokens", json!(5)),
        ]);
        assert_eq!(
            details(&standard)["output_token_details"],
            json!({"reasoning": 5})
        );
    }

    #[test]
    fn only_tokens_that_reach_the_chain_default_are_unmapped_usage() {
        let usage = ("gen_ai.usage.input_tokens", json!(3));
        // A wrapper's usage reaches the default: the counter's case.
        assert!(one("pydantic-ai", std::slice::from_ref(&usage)).unmapped_usage);
        // A span an earlier rule types, a chain answer included, is not.
        for typed in [
            ("gen_ai.operation.name", json!("chat")),
            ("langfuse.observation.type", json!("span")),
            ("ai.operationId", json!("ai.generateText")),
        ] {
            assert!(
                !one("x", &[typed.clone(), usage.clone()]).unmapped_usage,
                "{typed:?}"
            );
        }
        // Nor is a producer row's span, nor a default span without a count:
        // Claude's own names outside its scope are no token count.
        assert!(!one(CLAUDE_SCOPE, &claude(&[])).unmapped_usage);
        assert!(!one("x", &claude(&[])).unmapped_usage);
        assert!(!one("x", &[("gen_ai.usage.input_tokens", json!(-3))]).unmapped_usage);
        // Records of earlier rules never are.
        let old =
            crate::json::with_mapping_rules(6, || one("pydantic-ai", std::slice::from_ref(&usage)));
        assert!(!old.unmapped_usage);
    }

    /// Not captured: built from pydantic-ai 1.0.0's source, where `agent run`
    /// sets only `model_name`, `agent_name` and `logfire.msg` and, at its end,
    /// the summed `gen_ai.usage.*` of its `chat` calls.
    #[test]
    fn a_pydantic_ai_1_0_agent_run_over_its_calls_counts_once() {
        let spans = under(
            "pydantic-ai",
            vec![
                span(
                    1,
                    None,
                    "agent run",
                    &[
                        ("model_name", json!("gpt-4o-mini")),
                        ("agent_name", json!("agent")),
                        ("logfire.msg", json!("agent run")),
                        ("gen_ai.usage.input_tokens", json!(208)),
                        ("gen_ai.usage.output_tokens", json!(31)),
                    ],
                ),
                span(
                    2,
                    Some(1),
                    "chat gpt-4o-mini",
                    &[
                        ("gen_ai.operation.name", json!("chat")),
                        ("gen_ai.request.model", json!("gpt-4o-mini")),
                        ("gen_ai.usage.input_tokens", json!(84)),
                        ("gen_ai.usage.output_tokens", json!(15)),
                    ],
                ),
                span(
                    3,
                    Some(1),
                    "chat gpt-4o-mini",
                    &[
                        ("gen_ai.operation.name", json!("chat")),
                        ("gen_ai.request.model", json!("gpt-4o-mini")),
                        ("gen_ai.usage.input_tokens", json!(124)),
                        ("gen_ai.usage.output_tokens", json!(16)),
                    ],
                ),
            ],
        );
        assert_eq!(run_type(&spans[0]), "chain");
        assert_eq!(run_type(&spans[1]), "llm");
        assert_eq!(run_type(&spans[2]), "llm");
        assert_eq!(trace_total(&spans), 84 + 15 + 124 + 16);
    }

    /// Not captured: built from ADK 1.25.0's source, where the legacy
    /// `call_llm` span carries usage and a model around the
    /// `generate_content` span that carries them too.
    #[test]
    fn an_adk_call_llm_over_its_generate_content_counts_once() {
        let usage = [
            ("gen_ai.request.model", json!("gemini-2.5-flash")),
            ("gen_ai.system", json!("gcp.vertex.agent")),
            ("gen_ai.usage.input_tokens", json!(410)),
            ("gen_ai.usage.output_tokens", json!(22)),
        ];
        let mut call = usage.to_vec();
        call.push(("gen_ai.operation.name", json!("generate_content")));
        let spans = under(
            "gcp.vertex.agent",
            vec![
                span(1, None, "call_llm", &usage),
                span(2, Some(1), "generate_content gemini-2.5-flash", &call),
            ],
        );
        assert_eq!(run_type(&spans[0]), "chain");
        assert_eq!(run_type(&spans[1]), "llm");
        assert_eq!(trace_total(&spans), 432);
    }
}
