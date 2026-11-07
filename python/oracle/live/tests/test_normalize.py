"""Normalization cases computed from data-model 4.1 and 5, not product observations."""

from decimal import Decimal
from uuid import UUID

import pytest
from orrery_oracle_live.drivers import Operation
from orrery_oracle_live.machine import reported_cost
from orrery_oracle_live.normalize import normalize, reviewed_rules, stored

from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7


def test_null_array_is_unset_physical_array_and_time_clamps():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=4)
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
        ("post", 5),
        ("patch", 5),
        ("span", 1),
        ("span", 5),
        ("span", 7),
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
        ("langsmith-run", 4),
        ("langsmith-batch", 4),
        ("langsmith-multipart", 4),
        ("otlp-http-json", 6),
        ("otlp-http-protobuf", 6),
    ],
)
def test_each_protocol_family_expects_its_own_reviewed_version(protocol, rules):
    assert reviewed_rules(protocol) == rules


def test_rules_five_inputs_are_refused_not_ignored():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=6)
    fields = {"attributes": [{"key": "ai.model.id", "value": {"stringValue": "m"}}]}
    with pytest.raises(ValueError, match="rules v5 read ai"):
        normalize(Operation("span", fields), env, 0)


def test_a_reported_otlp_cost_keeps_its_number_and_doubles_compare_by_value():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=6)
    fields = {
        "traceId": "0" * 31 + "1",
        "spanId": "0" * 15 + "1",
        "name": "s",
        "startTimeUnixNano": "1000000000000",
        "attributes": [
            {"key": "langsmith.trace.session_id", "value": {"stringValue": str(rid)}},
            {"key": "x", "value": {"doubleValue": 1e-06}},
            *reported_cost(8),
        ],
    }
    row = normalize(Operation("span", fields), env, 0).row()
    assert row["total_cost"] == Decimal("0.0239934")
    assert reported_cost(7) == []
    product = {
        "source": "otlp",
        "usage_details": '{"total_cost":0.023993399999999998}',
        "attributes": '{"kind":"unspecified","span":{"langsmith.trace.session_id":"'
        + str(rid)
        + '","llm.cost.total":0.023993399999999998,"x":1e-6}}',
    }
    for key in ("usage_details", "attributes"):
        assert stored(row)[key] == stored(product)[key]
    # A LangSmith payload keeps its token: there the spelling is compared.
    assert stored({"usage_details": '{"c":1e-6}'}) != stored({"usage_details": '{"c":0.000001}'})
