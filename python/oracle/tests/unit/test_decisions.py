"""Regression vectors from the coordinator's accepted decision text."""

from dataclasses import replace
from itertools import permutations
from uuid import UUID

from orrery_oracle.model.canonical import dumps, loads
from orrery_oracle.model.events import Identity, timestamp_us
from orrery_oracle.model.merge import MergedRun, depth, forest_parents, select_identities
from orrery_oracle.model.usage import langsmith_usage


def test_d1_exact_number_lexemes():
    source = "[1E+004,-0,1e400,1.00,18446744073709551617,-0.0]"
    assert dumps(loads(source)) == source
    assert dumps(loads('{"z":1e+0,"a":1,"a":-0}')) == '{"a":-0,"z":1e+0}'


def test_o1_naive_utc_and_containing_microsecond():
    assert timestamp_us("1970-01-01T00:00:00.000001999") == 1
    assert timestamp_us("1969-12-31T23:59:59.999999999Z") == -1
    assert timestamp_us(-0.0001) == -1


def test_o7_integral_floats_and_overflow():
    assert (
        langsmith_usage({"usage_metadata": {"input_tokens": 3.0, "output_tokens": 2}}, {})[
            "total_tokens"
        ]
        == 5
    )
    value = langsmith_usage({"usage_metadata": {"input_tokens": 2**64 - 1, "output_tokens": 1}}, {})
    assert value["prompt_tokens"] == 2**64 - 1
    assert "total_tokens" not in value


def test_o4_cycle_repair_is_permutation_invariant():
    identity = Identity(UUID(int=1), UUID(int=2), UUID(int=3), UUID(int=4), 0)
    a = MergedRun(
        identity,
        {"parent_run_id": str(UUID(int=5))},
        {"has_start": True, "last_received_at": 1},
        {},
    )
    b = replace(
        a,
        identity=replace(identity, run_id=UUID(int=5)),
        values={"parent_run_id": str(UUID(int=4))},
    )
    for rows in permutations([a, b]):
        parents, anomalies = forest_parents(rows)
        assert parents[str(UUID(int=4))] is None
        assert anomalies == {str(UUID(int=4)), str(UUID(int=5))}
        assert depth(a, rows) == 0
        assert depth(b, rows) == 1
    conflict = replace(
        a,
        identity=replace(identity, project_id=UUID(int=8)),
        derived={"has_start": False, "last_received_at": 100},
    )
    assert select_identities([conflict, a])[str(identity.run_id)] == a
