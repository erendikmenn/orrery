"""Normalization cases computed from data-model 4.1 and 5, not product observations."""

from uuid import UUID

from orrery_oracle_live.drivers import Operation
from orrery_oracle_live.normalize import normalize, stored

from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7


def test_null_array_is_unset_physical_array_and_time_clamps():
    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1)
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


def test_unknown_mapping_rules_cannot_silently_use_v1():
    import pytest

    rid = UUID("00000000-0000-4000-8000-000000000001")
    env = Envelope(uuid7(1000, 1), 1_000_000, rid, 20, 1, mapping_rules=2)
    with pytest.raises(ValueError, match="unsupported mapping rules"):
        normalize(Operation("post", {}), env, 0)
