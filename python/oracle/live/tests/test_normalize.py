"""Normalization cases computed from data-model 4.1 and 5, not product observations."""

from uuid import UUID

import pytest
from orrery_oracle_live.drivers import Operation
from orrery_oracle_live.normalize import normalize, reviewed_rules, stored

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
        ("patch", 4),
        ("span", 1),
        ("span", 4),
        ("span", 6),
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
        ("otlp-http-json", 5),
        ("otlp-http-protobuf", 5),
    ],
)
def test_each_protocol_family_expects_its_own_reviewed_version(protocol, rules):
    assert reviewed_rules(protocol) == rules


def test_rules_five_inputs_are_refused_not_ignored():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=5)
    fields = {"attributes": [{"key": "ai.model.id", "value": {"stringValue": "m"}}]}
    with pytest.raises(ValueError, match="rules v5 read ai"):
        normalize(Operation("span", fields), env, 0)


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
