from dataclasses import replace
from itertools import permutations
from uuid import UUID

import pytest

from orrery_oracle.model.events import Envelope, Identity, make_event
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7
from orrery_oracle.model.merge import MergePolicy, depth, merge, merge_all

T = 1_798_000_000_000_000
IDENTITY = Identity(UUID(int=1), UUID(int=2), UUID(int=3), UUID(int=3), T)


def event(index, kind, values, *, time=T, seq=None, source="langsmith"):
    env = Envelope(
        uuid7(time // 1000, index), time, IDENTITY.workspace_id, index if seq is None else seq, 1
    )
    return make_event(
        IDENTITY, env, 0, kind, source, values, heartbeat_us=time if kind == "heartbeat" else None
    )


def test_all_24_orders_and_duplicate_delivery():
    rows = [
        event(1, "start", {"name": "start", "outputs": "big", "outputs_ref": "old", "tags": ["a"]}),
        event(2, "end", {"name": "end", "end_time": T, "outputs": "small"}, seq=0),
        event(3, "update", {"name": None, "tags": [], "extra": {}, "metadata": {}}),
        event(4, "heartbeat", {"outputs": "provisional", "prompt_tokens": 2}, time=T + 100),
    ]
    expected = merge(rows)
    for order in permutations(rows):
        result = merge(order)
        assert result == expected
        assert merge([*order, *order]).values == expected.values
    assert expected.values["name"] == "end"
    assert expected.values["outputs"] == "small"
    assert expected.values["outputs_ref"] is None
    assert expected.winners["outputs_ref"] == rows[1].event_id
    assert expected.values["tags"] == []
    assert expected.values["prompt_tokens"] == 2
    assert expected.derived["event_count"] == 4
    assert merge(rows * 2).derived["event_count"] == 8
    assert merge(rows * 2, MergePolicy(event_count="distinct_ids")).derived["event_count"] == 4


def test_every_merge_key_component():
    start = event(1, "start", {"name": "start"}, seq=100)
    update = event(2, "update", {"name": "update"}, seq=1)
    end = event(3, "end", {"name": "end", "end_time": T}, seq=0)
    assert merge([end, update, start]).values["name"] == "end"
    assert merge([update, start]).values["name"] == "update"
    later = event(4, "update", {"name": "later"}, time=T + 1, seq=0)
    assert merge([end, later]).values["name"] == "later"
    same = event(5, "update", {"name": "seq"}, time=T + 1, seq=1)
    assert merge([same, later]).values["name"] == "seq"
    # Deliberately select UUIDs where byte order and swapped-half order disagree.
    low = replace(
        same, event_id=UUID("00000001-0000-0000-ffff-ffffffffffff"), values={"name": "low"}
    )
    high = replace(
        same, event_id=UUID("00000002-0000-0000-0000-000000000000"), values={"name": "high"}
    )
    assert merge([high, low]).values["name"] == "high"


def test_null_empty_whole_values_and_set_flags():
    first = event(
        1,
        "start",
        {
            "tags": ["a"],
            "extra": {"a": 1},
            "metadata": {"a": "1"},
            "name": "name",
            "parent_run_id": str(UUID(int=9)),
        },
    )
    later = event(
        2,
        "update",
        {
            "tags": [],
            "tags_set": 0,
            "extra": {"b": 2},
            "metadata": {"b": "2"},
            "metadata_set": 1,
            "name": "",
            "parent_run_id": None,
        },
        time=T + 1,
    )
    result = merge([later, first])
    assert result.values["tags"] == ["a"]
    assert result.values["extra"] == {"b": 2}
    assert result.values["metadata"] == {"b": "2"}
    assert result.values["name"] == ""
    assert result.derived["is_root"] is False


def test_end_before_start_late_error_and_no_reopen():
    end = event(1, "end", {"end_time": T - 999})
    assert merge([end]).derived["status"] == "success"
    assert merge([end]).derived["latency_ms"] == 0
    start = event(2, "start", {"name": "late start"})
    error = event(3, "update", {"error": "", "end_time": None}, time=T + 100)
    result = merge([end, start, error])
    assert result.derived["status"] == "error"
    assert result.derived["has_start"] is True
    assert result.values["end_time"] == T - 999
    assert result.derived["last_received_at"] == T + 100
    assert merge([start]).derived["status"] == "pending"


def test_end_corrections_and_heartbeats():
    early = event(1, "end", {"end_time": T + 10, "outputs": "first"}, time=T + 20)
    earlier = event(2, "end", {"end_time": T + 5, "outputs": "earlier"}, time=T + 30)
    later = event(3, "end", {"end_time": T + 15, "outputs": "later"}, time=T + 40)
    heartbeat = event(4, "heartbeat", {"outputs": "heartbeat"}, time=T + 50)
    assert merge([early, earlier]).values["outputs"] == "first"
    result = merge([early, earlier, later, heartbeat])
    assert result.values["outputs"] == "later"
    assert result.derived["last_heartbeat_at"] == T + 50
    assert result.derived["last_heartbeat_received_at"] == T + 50
    otlp = event(5, "start", {}, source="otlp")
    assert merge([otlp]).derived["has_start"] is False
    assert merge([otlp], MergePolicy(has_start="all_starts")).derived["has_start"] is True


def test_identity_isolation_and_immutable_event_content():
    one = event(1, "start", {"name": "one"})
    other = replace(one, identity=replace(IDENTITY, workspace_id=UUID(int=9)))
    assert len(merge_all([one, other])) == 2
    with pytest.raises(ValueError, match="conflicting identities"):
        merge([one, other])
    with pytest.raises(ValueError, match="immutable"):
        merge([one, replace(one, values={"name": "different"})])
    with pytest.raises(ValueError, match="empty"):
        merge([])


def test_depth_missing_ancestors_and_cycles():
    parent = merge([event(1, "start", {"parent_run_id": str(UUID(int=9))})])
    assert depth(parent, []) == 1
    dotted = build_dotted_order(
        (Segment(T, UUID(int=1)), Segment(T, UUID(int=2)), Segment(T, IDENTITY.run_id))
    )
    assert merge([event(1, "start", {"dotted_order": dotted})]).derived["depth"] == 2
    child = merge(
        [
            replace(
                event(2, "start", {"parent_run_id": str(IDENTITY.run_id)}),
                identity=replace(IDENTITY, run_id=UUID(int=4)),
            )
        ]
    )
    assert depth(child, [parent]) == 2
    cyclic = merge([event(1, "start", {"parent_run_id": str(IDENTITY.run_id)})])
    with pytest.raises(ValueError, match="cycle"):
        depth(cyclic, [cyclic])
