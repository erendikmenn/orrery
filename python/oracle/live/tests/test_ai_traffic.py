"""The plans draw every source and render to attributes the model can read."""

import json
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from uuid import UUID

import pytest
from hypothesis import given, settings
from orrery_oracle_live import ai_traffic
from orrery_oracle_live.checker import search_tokens
from orrery_oracle_live.drivers import Operation, object_json, otlp
from orrery_oracle_live.machine import TracingMachine
from orrery_oracle_live.normalize import normalize
from orrery_oracle_live.policy import DEFAULT_POLICY

from orrery_oracle.model.canonical import dumps, loads
from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import uuid7

SESSION = "00000000-0000-4000-8000-000000000001"
REPRO = Path(__file__).parents[1] / "repros/rules-5-mapping.json"
TRUNCATED = Path(__file__).parents[1] / "repros/first-chunk-truncated.json"
EDGES = Path(__file__).parents[1] / "repros/rules-5-edges.json"


def request(plan, *, protobuf):
    span = {
        "traceId": "0" * 31 + "1",
        "spanId": "0" * 15 + "2",
        "name": "n",
        "startTimeUnixNano": "1000000000",
        "attributes": [
            {"key": "langsmith.trace.session_id", "value": {"stringValue": SESSION}},
            *ai_traffic.attributes(plan, "scope", 7),
        ],
    }
    return otlp([span], protobuf=protobuf)


@settings(max_examples=60, deadline=None)
@given(ai_traffic.plans())
def test_a_plan_survives_replay_and_both_otlp_encodings(plan):
    replayed = loads(dumps(plan))
    env = Envelope(uuid7(1000, 1), 1_000_000, UUID(SESSION), 20, 1, mapping_rules=9)
    rows = [
        normalize(op, env, 0).row()
        for protobuf in (False, True)
        for op in request(replayed, protobuf=protobuf).operations()
    ]
    assert rows[0]["run_type"] == rows[1]["run_type"]
    assert rows[0]["inputs"] == rows[1]["inputs"]
    assert rows[0]["first_token_time"] == rows[1]["first_token_time"]
    assert json.loads(str(rows[0]["attributes"])) == json.loads(str(rows[1]["attributes"]))


def test_the_operations_cover_every_kind_of_rule_six():
    operations = set(ai_traffic.OPERATIONS)
    assert operations >= ai_traffic.MODEL_CALLS
    assert operations >= ai_traffic.EMBEDDINGS
    assert {ai_traffic.TOOL_CALL, "ai.generateText", None} <= operations


def test_coverage_names_each_source_a_plan_sent():
    plan = {
        **ai_traffic.EMPTY_PLAN,
        "operation": "ai.toolCall",
        "inputs": [["ai.toolCall.args", "object"]],
        "above": ["input"],
        "tokens": 3,
    }
    assert set(ai_traffic.coverage(plan)) == {
        "ai-operation-ai.toolCall",
        "ai-inputs-ai.toolCall.args",
        "ai-above-input",
        "ai-tokens",
    }


def test_a_plan_keeps_its_wire_types():
    plan = {
        **ai_traffic.EMPTY_PLAN,
        "first_chunk": 12.5,
        "tokens": 3,
        "metadata": [["team", "flag"], ["ls_provider", "list"]],
    }
    values = {
        str(object_json(item)["key"]): item["value"]
        for item in ai_traffic.attributes(plan, "scope", 7)
    }
    assert values["ai.response.msToFirstChunk"] == {"doubleValue": 12.5}
    assert values["ai.usage.tokens"] == {"intValue": "3"}
    assert values["ai.telemetry.metadata.team"] == {"boolValue": True}
    assert values["ai.telemetry.metadata.ls_provider"] == {
        "arrayValue": {"values": [{"stringValue": "a"}, {"stringValue": "b"}]}
    }


def test_the_model_reads_a_rendered_plan_without_a_span_helper():
    plan = {**ai_traffic.EMPTY_PLAN, "operation": "ai.embed.doEmbed", "tokens": 3.0}
    (op,) = request(plan, protobuf=True).operations()
    assert isinstance(op, Operation)
    env = Envelope(uuid7(1000, 1), 1_000_000, UUID(SESSION), 20, 1, mapping_rules=9)
    row = normalize(op, env, 0).row()
    assert (row["run_type"], row["prompt_tokens"]) == ("embedding", 3)


def machine(tmp_path):
    campaign = SimpleNamespace(
        started=0,
        directory=tmp_path,
        endpoint="http://127.0.0.1:1",
        probes=None,
        seed=1,
        policy=DEFAULT_POLICY,
        revision="test",
        # Each sequence asks the campaign for its own workspaces; offline, one answer.
        workspace=lambda driver, index: (str(UUID(int=1)), SESSION),
        global_prices=[],
    )
    return TracingMachine(campaign)


def action(plan, transport):
    return {
        "action": "deliver",
        "slot": 1,
        "workspace": 0,
        "kind": "end",
        "transport": transport,
        "variant": 0,
        "skew": 0,
        "ai": plan,
    }


def test_an_ai_action_sends_its_plan_and_nothing_a_rule_above_would_read(tmp_path):
    plan = {**ai_traffic.EMPTY_PLAN, "operation": "ai.toolCall"}
    subject = machine(tmp_path)
    request, workspace = subject.request(action(plan, "otlp-json"))
    subject.driver.close()
    (op,) = request.operations()
    keys = {str(object_json(item)["key"]) for item in op.fields["attributes"]}
    assert keys == {"langsmith.trace.session_id", "ai.operationId"}
    assert workspace == str(UUID(int=1))
    assert op.fields["parentSpanId"]
    assert op.fields["endTimeUnixNano"]


def test_a_recorded_plan_without_an_ai_entry_keeps_its_span(tmp_path):
    subject = machine(tmp_path)
    request, _ = subject.request({**action(None, "otlp-json")})
    subject.driver.close()
    (op,) = request.operations()
    keys = {str(object_json(item)["key"]) for item in op.fields["attributes"]}
    assert "langsmith.span.kind" in keys


def plan_with(operation, **entries):
    return {**ai_traffic.EMPTY_PLAN, "operation": operation, **entries}


@pytest.mark.parametrize(
    "plan",
    [
        plan_with("ai.generateText.doGenerate", models=[["ai.model.id", "oracle-model-a"]]),
        plan_with("ai.generateText", models=[["ai.model.id", "oracle-model-a"]]),
        plan_with("ai.embed.doEmbed", tokens=3),
        plan_with("ai.embed.doEmbed", above=["span-kind"]),
        plan_with("ai.embed", tokens=3, above=["input"]),
        plan_with(None, tokens=3, above=["span-kind"]),
    ],
)
def test_the_traffic_keeps_what_the_contract_settles(plan):
    assert ai_traffic.settled(plan) == plan


def test_settling_a_plan_drops_only_the_names_in_question():
    plan = plan_with(
        "ai.toolCall",
        models=[["ai.model.id", "oracle-model-a"]],
        inputs=[["ai.toolCall.args", "object"]],
    )
    assert ai_traffic.settled(plan) == {**plan, "models": []}


def test_an_embedding_keeps_its_tokens_when_its_model_names_are_dropped():
    plan = plan_with("ai.embed.doEmbed", models=[["ai.model.id", "oracle-model-b"]], tokens=3)
    assert ai_traffic.settled(plan) == {**plan, "models": []}


def test_a_span_typed_above_rule_six_loses_its_tokens_too():
    plan = plan_with("ai.embed.doEmbed", tokens=3, above=["operation"])
    assert ai_traffic.settled(plan) == {**plan, "tokens": None}


@pytest.mark.xfail(
    strict=True,
    reason="open: is an embedding a model call of rule 6? The product reads ai.model.* there",
)
def test_an_embedding_that_names_its_model_is_sent():
    plan = plan_with("ai.embed.doEmbed", models=[["ai.model.id", "oracle-model-a"]])
    assert ai_traffic.settled(plan) == plan


@pytest.mark.xfail(
    strict=True,
    reason="open: is a tool call a model call of rule 6? The product reads ai.model.* there",
)
def test_a_tool_call_that_names_a_model_is_sent():
    plan = plan_with("ai.toolCall", models=[["ai.model.id", "oracle-model-a"]])
    assert ai_traffic.settled(plan) == plan


@pytest.mark.xfail(
    strict=True,
    reason="open: does a rule above rule 6 stop ai.model.* and ai.usage.tokens being read?",
)
@pytest.mark.parametrize("above", ["span-kind", "operation"])
def test_a_span_typed_above_rule_six_that_names_a_model_is_sent(above):
    plan = plan_with(
        "ai.generateText.doGenerate",
        models=[["ai.model.id", "oracle-model-a"]],
        above=[above],
    )
    assert ai_traffic.settled(plan) == plan


def test_the_rules_5_plan_sends_every_source_and_stays_settled():
    plan = loads(REPRO.read_text())
    sent = set()
    for action_entry in plan:
        entry = action_entry["ai"]
        assert ai_traffic.settled(entry) == entry
        sent.update(ai_traffic.coverage(entry))
    assert {"ai-inputs-" + name for name in ai_traffic.INPUT_SOURCES} <= sent
    assert {"ai-outputs-" + name for name in ai_traffic.OUTPUT_SOURCES} <= sent
    assert {"ai-models-" + name for name in ai_traffic.MODEL_KEYS} <= sent
    assert {"ai-operation-" + str(name) for name in ai_traffic.MODEL_CALLS} <= sent
    assert {"ai-operation-" + str(name) for name in ai_traffic.EMBEDDINGS} <= sent
    assert {"ai-tokens", "ai-first_chunk", "ai-metadata-team"} <= sent


@pytest.mark.xfail(
    strict=True,
    reason="open: section 4.1 does not say the items of an array attribute are JSON text",
)
def test_an_array_of_json_text_is_sent_as_the_sdk_sends_ai_values():
    items = ai_traffic.FORMS["array"]("quoted")
    assert any(item.startswith('"') for item in items)


def test_one_text_is_found_only_through_the_turkish_fold():
    plan = {**ai_traffic.EMPTY_PLAN, "inputs": [["ai.prompt", "bare"]], "text": 6}
    values = {
        str(object_json(item)["key"]): item["value"]
        for item in ai_traffic.attributes(plan, "scope", 7)
    }
    text = str(values["ai.prompt"]["stringValue"])
    assert "plain" not in text.lower()
    assert search_tokens(text) == {"plain"}


def test_no_two_entries_above_send_the_same_attribute():
    assert ai_traffic.disjoint(["operation", "input", "first-chunk"])
    assert not ai_traffic.disjoint(["operation", "embeddings-operation"])
    assert not ai_traffic.disjoint(["input", "empty-input"])


@settings(max_examples=200, deadline=None)
@given(ai_traffic.plans())
def test_a_drawn_plan_never_sends_an_attribute_twice(plan):
    keys = [str(object_json(item)["key"]) for item in ai_traffic.attributes(plan, "scope", 7)]
    assert len(keys) == len(set(keys))


def test_the_traffic_reaches_the_edges_the_unit_tests_name():
    """Rule 3 over rule 6 on a model call, a 1,024-byte thread id, empty `*.value`."""
    plan = plan_with(
        "ai.generateText.doGenerate",
        above=["embeddings-operation", "empty-input", "empty-output"],
        inputs=[["ai.prompt", "object"]],
        outputs=[["ai.response.object", "object"]],
        metadata=[["thread_id", "limit"]],
    )
    assert ai_traffic.settled(plan) == {**plan, "models": [], "tokens": None}
    (op,) = request(plan, protobuf=False).operations()
    env = Envelope(uuid7(1000, 1), 1_000_000, UUID(SESSION), 20, 1, mapping_rules=9)
    row = normalize(op, env, 0).row()
    assert row["run_type"] == "embedding"
    assert (row["inputs"], row["outputs"]) == ('{"text":"plain"}', '{"text":"plain"}')
    assert row["thread_id"] == "limit-scope".ljust(1024, "t")


def truncated_us(seconds):
    """Seconds held in a double, multiplied back to microseconds and truncated."""
    return int(seconds * 1e6)


def test_the_traffic_sends_first_chunks_that_truncating_a_double_gets_wrong():
    """P4: the contract's start plus that many milliseconds or seconds, whole microseconds."""
    exact = {value: int(Decimal(str(value)) * 1000) for value in (1001, 4.1)}
    milliseconds = [value for value in ai_traffic.FIRST_CHUNK_VALUES if value is not None]
    wrong = {
        value
        for value in milliseconds
        if truncated_us(float(value) / 1e3) != int(Decimal(str(value)) * 1000)
    }
    assert wrong == set(exact)
    seconds = [
        value
        for name in ("first-chunk", "late-first-chunk")
        for key, value in ai_traffic.ABOVE[name]("t", "s")
    ]
    assert any(truncated_us(value) != int(Decimal(str(value)) * 1_000_000) for value in seconds)
    for value, offset in exact.items():
        plan = {
            **ai_traffic.EMPTY_PLAN,
            "operation": "ai.streamText.doStream",
            "first_chunk": value,
        }
        (op,) = request(plan, protobuf=True).operations()
        env = Envelope(uuid7(1000, 1), 1_000_000, UUID(SESSION), 20, 1, mapping_rules=9)
        assert normalize(op, env, 0).row()["first_token_time"] == 1_000_000 + offset


def test_the_first_chunk_repro_sends_both_units():
    plan = loads(TRUNCATED.read_text())
    sent = set()
    for action_entry in plan:
        entry = action_entry["ai"]
        assert ai_traffic.settled(entry) == entry
        sent.update(ai_traffic.coverage(entry))
    assert {"ai-first_chunk", "ai-above-late-first-chunk"} <= sent


def test_the_edges_plan_sends_each_edge_and_stays_settled():
    plan = loads(EDGES.read_text())
    sent = set()
    for action_entry in plan:
        entry = action_entry["ai"]
        assert ai_traffic.settled(entry) == entry
        assert ai_traffic.disjoint(entry["above"])
        sent.update(ai_traffic.coverage(entry))
    above = {"embeddings-operation", "empty-input", "empty-output"}
    assert {"ai-above-" + name for name in above} <= sent
    assert ["thread_id", "limit"] in [pair for a in plan for pair in a["ai"]["metadata"]]
    assert 6 in [a["ai"]["text"] for a in plan]
