"""Normalization cases computed from data-model 4.1 and 5, not product observations."""

from decimal import Decimal
from uuid import UUID

import pytest
from orrery_oracle_live.drivers import Operation, Request
from orrery_oracle_live.machine import reported_cost
from orrery_oracle_live.normalize import normalize, reviewed_rules, stored

from orrery_oracle.model.canonical import dumps, loads
from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7


def test_null_array_is_unset_physical_array_and_time_clamps():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=5)
    fields = {
        "id": str(rid),
        "trace_id": str(rid),
        "session_id": str(rid),
        "dotted_order": build_dotted_order((Segment(900_000, rid),)),
        "end_time": 1_000_000,
        "tags": None,
    }
    prediction = normalize(Operation("patch", fields), env, 0)
    assert prediction.row()["tags"] == []
    assert prediction.row()["tags_set"] == 0
    assert prediction.event.event_us == 301_000_000
    assert prediction.event.values["end_time"] == 1_000_000_000


def test_complete_json_preview_preserves_accepted_d1_number_spelling():
    assert stored({"outputs_preview": '{"cost":1e-6}'}) == {"outputs_preview": '{"cost":1e-6}'}
    assert stored({"outputs_preview": '{"partial":'}) == {"outputs_preview": '{"partial":'}


@pytest.mark.parametrize(
    ("kind", "rules"),
    [
        ("post", 1),
        ("post", 3),
        ("post", 4),
        ("post", 6),
        ("span", 6),
        ("patch", 4),
        ("span", 1),
        ("span", 5),
        ("span", 8),
        ("span", 10),
    ],
)
def test_only_the_reviewed_mapping_rules_of_a_family_are_read(kind, rules):
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=rules)
    with pytest.raises(ValueError, match="unsupported mapping rules"):
        normalize(Operation(kind, {}), env, 0)


@pytest.mark.parametrize(
    ("protocol", "rules"),
    [
        ("langsmith-run", 5),
        ("langsmith-batch", 5),
        ("langsmith-multipart", 5),
        ("otlp-http-json", 9),
        ("otlp-http-protobuf", 9),
    ],
)
def test_each_protocol_family_expects_its_own_reviewed_version(protocol, rules):
    assert reviewed_rules(protocol) == rules


def span(*attributes):
    return Operation(
        "span",
        {
            "traceId": "0" * 31 + "1",
            "spanId": "0" * 15 + "2",
            "startTimeUnixNano": "1000000000",
            "attributes": [
                {
                    "key": "langsmith.trace.session_id",
                    "value": {"stringValue": "00000000-0000-4000-8000-000000000001"},
                },
                *attributes,
            ],
        },
    )


def predict(*attributes):
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=9)
    return normalize(span(*attributes), env, 0).row()


def run_fields(**extra_fields):
    rid = UUID("00000000-0000-4000-8000-000000000001")
    return {
        "id": str(rid),
        "trace_id": str(rid),
        "session_id": str(rid),
        "dotted_order": build_dotted_order((Segment(900_000, rid),)),
        **extra_fields,
    }


def rules_five():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    return Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=5)


def test_a_patchs_empty_extra_provides_nothing():
    fields = run_fields(extra={}, name="ended")
    row = normalize(Operation("patch", fields), rules_five(), 0).row()
    assert row["extra"] is None
    assert row["metadata_set"] == 0
    assert row["name"] == "ended"
    assert fields["extra"] == {}, "the operation itself is left as it was"


def test_a_posts_empty_extra_stays_a_value():
    row = normalize(Operation("post", run_fields(extra={})), rules_five(), 0).row()
    assert row["extra"] == "{}"
    assert (row["metadata"], row["metadata_set"]) == ({}, 1)


def test_an_extra_without_metadata_provides_an_empty_map():
    fields = run_fields(extra={"runtime": {"sdk": "langsmith-py"}})
    row = normalize(Operation("patch", fields), rules_five(), 0).row()
    assert (row["metadata"], row["metadata_set"]) == ({}, 1)
    assert row["thread_id"] is None


def test_an_explicit_empty_metadata_clears_and_names_the_map():
    fields = run_fields(extra={"metadata": {}})
    row = normalize(Operation("patch", fields), rules_five(), 0).row()
    assert row["extra"] == '{"metadata":{}}'
    assert (row["metadata"], row["metadata_set"]) == ({}, 1)


def text(key, value):
    return {"key": key, "value": {"stringValue": value}}


def test_an_attribute_outside_the_declared_set_is_refused_not_ignored():
    with pytest.raises(ValueError, match=r"traceloop\.span\.kind"):
        predict(text("traceloop.span.kind", "tool"))


def test_an_ai_name_the_contract_does_not_read_only_reaches_the_raw_attributes():
    row = predict(
        text("ai.operationId", "ai.generateText"),
        {"key": "ai.usage.inputTokens", "value": {"intValue": "9"}},
    )
    assert row["run_type"] == "chain"
    assert row["prompt_tokens"] is None
    assert '"ai.usage.inputTokens":9' in str(row["attributes"])


def test_rules_five_fills_the_columns_of_a_model_call():
    row = predict(
        text("ai.operationId", "ai.streamText.doStream"),
        text("ai.model.id", "m"),
        text("ai.model.provider", "p"),
        text("ai.prompt.messages", '[{"role":"user","content":"hi"}]'),
        text("ai.response.text", '{"kept":"as text"}'),
        {"key": "ai.response.msToFirstChunk", "value": {"doubleValue": 12.5}},
        text("ai.telemetry.metadata.team", "lab"),
    )
    assert (row["run_type"], row["model"], row["provider"]) == ("llm", "m", "p")
    assert row["inputs"] == '{"messages":[{"content":"hi","role":"user"}]}'
    assert row["outputs"] == '{"output":"{\\"kept\\":\\"as text\\"}"}'
    assert row["first_token_time"] == 1_000_000 + 12_500
    assert row["metadata"] == {"team": "lab", "ls_model_name": "m", "ls_provider": "p"}
    assert row["extra"] == '{"metadata":{"ls_model_name":"m","ls_provider":"p","team":"lab"}}'


def test_a_higher_source_keeps_an_ai_attribute_from_a_column():
    row = predict(
        text("ai.operationId", "ai.generateText.doGenerate"),
        text("ai.model.id", "m"),
        text("gen_ai.request.model", "request"),
        text("input.value", "above"),
        text("ai.prompt", "last"),
    )
    assert row["model"] == "request"
    assert row["inputs"] == '{"input":"above"}'


def test_ai_usage_tokens_count_on_an_embedding_only():
    tokens = {"key": "ai.usage.tokens", "value": {"doubleValue": 3.0}}
    assert predict(text("ai.operationId", "ai.embed.doEmbed"), tokens)["prompt_tokens"] == 3
    assert predict(text("ai.operationId", "ai.embed"), tokens)["prompt_tokens"] is None


def test_an_array_attribute_is_kept_in_the_raw_attributes_with_its_long_strings_cut():
    long = "x" * 9000
    array = {
        "key": "ai.values",
        "value": {"arrayValue": {"values": [{"stringValue": long}]}},
    }
    row = predict(array)
    assert row["inputs"] == '{"input":["' + long + '"]}'
    assert '"truncated":{"span":["ai.values"]}' in str(row["attributes"])
    assert long not in str(row["attributes"])


@pytest.mark.parametrize("field", ["input", "output"])
def test_an_empty_value_attribute_counts_as_absent(field):
    source = "ai.prompt" if field == "input" else "ai.response.object"
    row = predict(
        text(field + ".value", ""),
        text(field + ".mime_type", "application/json"),
        text(source, '{"from":"ai"}'),
    )
    assert row[field + "s"] == '{"from":"ai"}'


def integer_value(key, value):
    return {"key": key, "value": {"intValue": str(value)}}


def test_a_genai_chat_span_fills_its_columns_from_the_contract():
    """The names a GenAI exporter sends on a model call, as the reality adapter sends them."""
    row = predict(
        text("gen_ai.operation.name", "chat"),
        text("gen_ai.provider.name", "anthropic"),
        text("gen_ai.request.model", "requested"),
        text("gen_ai.response.model", "answered"),
        text("gen_ai.input.messages", '[{"role":"user","content":"fix it"}]'),
        text("gen_ai.output.messages", '[{"role":"assistant","content":"fixed"}]'),
        integer_value("gen_ai.usage.input_tokens", 9_329),
        integer_value("gen_ai.usage.output_tokens", 436),
        integer_value("gen_ai.usage.cache_read.input_tokens", 8_307),
        integer_value("gen_ai.usage.cache_creation.input_tokens", 1_016),
        integer_value("gen_ai.usage.reasoning.output_tokens", 0),
    )
    assert (row["run_type"], row["model"], row["provider"]) == ("llm", "answered", "anthropic")
    assert row["inputs"] == '{"messages":[{"content":"fix it","role":"user"}]}'
    assert row["outputs"] == '{"messages":[{"content":"fixed","role":"assistant"}]}'
    assert (row["prompt_tokens"], row["completion_tokens"], row["total_tokens"]) == (
        9_329,
        436,
        9_765,
    )
    assert loads(str(row["usage_details"])) == {
        "input_tokens": 9_329,
        "output_tokens": 436,
        "total_tokens": 9_765,
        "input_token_details": {"cache_read": 8_307, "cache_creation": 1_016},
        "output_token_details": {"reasoning": 0},
    }
    assert row["metadata"] == {"ls_model_name": "answered", "ls_provider": "anthropic"}


def test_an_invoke_agent_root_is_an_agent_chain_with_its_thread():
    row = predict(
        text("gen_ai.operation.name", "invoke_agent"),
        text("gen_ai.provider.name", "openai"),
        text("gen_ai.request.model", "requested"),
        text("gen_ai.conversation.id", "conversation"),
        text("gen_ai.input.messages", '[{"role":"user","content":"task"}]'),
    )
    assert row["run_type"] == "chain"
    assert row["thread_id"] == "conversation"
    assert row["metadata"] == {
        "ls_model_name": "requested",
        "ls_provider": "openai",
        "ls_agent": "true",
    }
    assert row["prompt_tokens"] is None


def test_a_genai_tool_span_reads_its_arguments_and_result():
    row = predict(
        text("gen_ai.operation.name", "execute_tool"),
        text("gen_ai.tool.call.arguments", '{"file_path":"calc.py"}'),
        text("gen_ai.tool.call.result", "def add(a, b):"),
    )
    assert row["run_type"] == "tool"
    assert row["inputs"] == '{"file_path":"calc.py"}'
    assert row["outputs"] == '{"output":"def add(a, b):"}'


def test_a_default_redacted_key_is_removed_before_the_declared_set_is_asked():
    row = predict({"key": "user.email", "value": {"stringValue": "a@example.invalid"}})
    assert '"redacted":{"span":["user.email"]}' in stored(row)["attributes"]
    assert "a@example.invalid" not in row["attributes"]


def test_a_reported_otlp_cost_keeps_its_number_and_doubles_compare_by_value():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=9)
    fields = {
        "traceId": "0" * 31 + "1",
        "spanId": "0" * 15 + "1",
        "name": "s",
        "startTimeUnixNano": "1000000000000",
        "attributes": [
            {"key": "langsmith.trace.session_id", "value": {"stringValue": str(rid)}},
            {"key": "ai.x", "value": {"doubleValue": 1e-06}},
            *reported_cost(8),
        ],
    }
    row = normalize(Operation("span", fields), env, 0).row()
    assert row["total_cost"] == Decimal("0.0239934")
    assert reported_cost(7) == []
    product = {
        "source": "otlp",
        "usage_details": '{"total_cost":0.023993399999999998}',
        "attributes": '{"kind":"unspecified","span":{"ai.x":1e-6,"langsmith.trace.session_id":"'
        + str(rid)
        + '","llm.cost.total":0.023993399999999998}}',
    }
    for key in ("usage_details", "attributes"):
        assert stored(row)[key] == stored(product)[key]
    # A LangSmith payload keeps its token: there the spelling is compared.
    assert stored({"usage_details": '{"c":1e-6}'}) != stored({"usage_details": '{"c":0.000001}'})


def integer(key, value):
    return {"key": key, "value": {"intValue": str(value)}}


def claude_span(scope):
    fields = span(
        text("span.type", "llm_request"),
        text("gen_ai.request.model", "claude-haiku-5-5"),
        integer("input_tokens", 2),
        integer("cache_read_tokens", 1_906),
        integer("cache_creation_tokens", 8_992),
        integer("output_tokens", 369),
        integer("ttft_ms", 1_508),
    ).fields
    return Operation("span", fields, scope)


def test_a_claude_code_span_under_its_scope_is_a_model_run_of_rules_seven():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=9)
    row = normalize(claude_span("com.anthropic.claude_code.tracing"), env, 0).row()
    assert row["run_type"] == "llm"
    assert (row["prompt_tokens"], row["completion_tokens"], row["total_tokens"]) == (
        10_900,
        369,
        11_269,
    )
    assert loads(row["usage_details"])["input_token_details"] == {
        "cache_read": 1_906,
        "cache_creation": 8_992,
    }
    assert row["first_token_time"] == 1_000_000 + 1_508_000
    # The same span under another scope matches no row: a chain whose own token
    # names read nothing.
    other = normalize(claude_span("claude_code"), env, 0).row()
    assert other["run_type"] == "chain"
    assert (other["prompt_tokens"], other["usage_details"], other["first_token_time"]) == (
        None,
        None,
        None,
    )


def test_an_otlp_request_hands_each_span_its_scope():
    body = dumps(
        {
            "resourceSpans": [
                {
                    "scopeSpans": [
                        {"scope": {"name": "com.anthropic.claude_code.tracing"}, "spans": [{}]},
                        {"spans": [{}]},
                    ]
                }
            ]
        }
    ).encode()
    ops = Request("POST", "/v1/traces", body, "otlp-http-json", {}).operations()
    assert [op.scope for op in ops] == ["com.anthropic.claude_code.tracing", ""]
