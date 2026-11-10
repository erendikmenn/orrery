"""Hand-computed counts and interpolation from OpenAPI StatsBucket."""

from decimal import Decimal
from types import SimpleNamespace
from uuid import UUID

from orrery_oracle_live.aggregates import (
    check_traces,
    quantile,
    rootless_counts,
    stats,
    threads,
    within_contract,
)

from orrery_oracle.model.events import Identity
from orrery_oracle.model.merge import MergedRun


def run(number, *, kind="chain", parent=None, latency=10, cost=None, thread=None):
    uid = UUID(int=number)
    return MergedRun(
        Identity(UUID(int=1), UUID(int=2), UUID(int=3), uid, number * 1000),
        {
            "run_type": kind,
            "parent_run_id": parent,
            "total_cost": cost,
            "thread_id": thread,
            "total_tokens": 7,
            "end_time": 200000,
        },
        {"is_root": parent is None, "status": "success", "latency_ms": latency},
        {},
    )


def traced(number, trace, *, kind="chain", parent=None, thread=None, status="success"):
    """A run of its own trace, with a receive time as `select_identities` needs."""
    uid = UUID(int=number)
    return MergedRun(
        Identity(UUID(int=1), UUID(int=2), UUID(int=trace), uid, number * 1000),
        {"run_type": kind, "parent_run_id": parent, "thread_id": thread, "total_tokens": 7},
        {"is_root": parent is None, "status": status, "latency_ms": None, "last_received_at": 1},
        {},
    )


def test_only_model_usage_contributes_but_root_only_does_not_drop_child_usage():
    rows = [
        run(3, cost=Decimal("0.7")),
        run(4, kind="llm", parent=str(UUID(int=3)), cost=Decimal("0.7")),
    ]
    result = stats(rows, root_only=True)
    assert result["run_count"] == 1
    assert result["total_tokens"] == 7
    assert result["total_cost"] == Decimal("0.7")
    assert stats(rows, root_only=False)["run_count"] == 2


def test_quantiles_interpolate_and_empty_cost_remains_unknown():
    assert quantile([Decimal(10), Decimal(30)], Decimal("0.5")) == 20
    assert quantile([Decimal(10), Decimal(30)], Decimal("0.99")) == 29.8
    result = stats([], root_only=True)
    assert result["total_tokens"] == 0
    assert result["total_cost"] is None
    assert result["latency_p50_ms"] is None


def test_a_quantile_is_rounded_to_a_microsecond_and_only_near_a_tie_allows_a_neighbour():
    exact = quantile([Decimal(100), Decimal(100), Decimal(100), Decimal(600100)], Decimal("0.99"))
    assert exact == 582100
    assert within_contract({"p": exact}, {"p": 582100.0}) == {"p": 582100.0}
    # Not a tie: a microsecond off is not the rounding the contract states.
    assert within_contract({"p": exact}, {"p": 582100.001}) == {"p": 582100.001}
    assert within_contract({"p": exact}, {"p": 582099.999}) == {"p": 582099.999}
    # 1.0005 ms is halfway between two microseconds: either neighbour, and only those.
    tie = quantile([Decimal("1.0005")], Decimal("0.5"))
    assert tie == 1.001
    assert within_contract({"p": tie}, {"p": 1.0}) == {"p": 1.001}
    assert within_contract({"p": tie}, {"p": 1.001}) == {"p": 1.001}
    assert within_contract({"p": tie}, {"p": 1.002}) == {"p": 1.002}
    assert within_contract({"p": tie}, {"p": 1.0005}) == {"p": 1.0005}
    # None and other fields pass through.
    assert within_contract({"p": None, "q": 1}, {"p": None, "q": 2}) == {"p": None, "q": 2}


def test_a_near_tie_within_binary64_error_allows_a_neighbour_and_no_wider():
    # 7048 runs of 2249.884 ms and 72 of 19661935.255 ms: the exact p99 is
    # 15926595.03451, and ClickHouse answers 15926595.034499986 (data-model 13).
    near = quantile([Decimal("2249.884")] * 7048 + [Decimal("19661935.255")] * 72, Decimal("0.99"))
    assert near == 15926595.035
    assert within_contract({"p": near}, {"p": 15926595.034}) == {"p": 15926595.035}
    assert within_contract({"p": near}, {"p": 15926595.035}) == {"p": 15926595.035}
    # Not the neighbour of the tie: beyond what the sentence allows.
    assert within_contract({"p": near}, {"p": 15926595.036}) == {"p": 15926595.036}
    assert within_contract({"p": near}, {"p": 15926595.033}) == {"p": 15926595.033}
    # A small sample near a tie, but outside binary64 error of it, keeps one answer.
    far = quantile([Decimal(0), Decimal("2.0009999")], Decimal("0.5"))
    assert within_contract({"p": far}, {"p": 1.001}) == {"p": 1.001}


def test_thread_counts_roots_and_rolls_up_model_children_once():
    rows = [
        run(3, thread="chat"),
        run(4, kind="llm", parent=str(UUID(int=3)), thread="chat", cost=Decimal("0.02")),
    ]
    result = threads(rows)["chat"]
    assert result["turn_count"] == 1
    assert result["total_tokens"] == 7
    assert result["total_cost"] == Decimal("0.02")


def test_first_token_median_counts_only_the_runs_that_streamed():
    streamed = [
        MergedRun(
            Identity(UUID(int=1), UUID(int=2), UUID(int=3), UUID(int=number), 1_000),
            {"first_token_time": first_token, "end_time": 200_000},
            {"is_root": True, "status": "success", "latency_ms": 10},
            {},
        )
        for number, first_token in ((3, 2_000), (4, 5_500), (5, None))
    ]
    assert stats(streamed, root_only=True)["first_token_p50_ms"] == 2.75
    assert stats(streamed[2:], root_only=True)["first_token_p50_ms"] is None


def test_rootless_turns_count_as_turns_and_outcomes_stay_on_roots():
    rows = [
        run(3, thread="chat"),
        run(4, kind="llm", parent=str(UUID(int=3)), thread="chat"),
        # Another trace, whose parent never arrived.
        traced(5, 6, kind="llm", parent=str(UUID(int=99)), thread="chat"),
        traced(6, 6, parent=str(UUID(int=5)), status="error"),
    ]
    result = threads(rows)["chat"]
    assert result["turn_count"] == 2
    assert result["rootless_turn_count"] == 1
    assert result["error_count"] == 0
    assert result["rootless_error_turn_count"] == 1
    assert result["first_start_time"] == 3000
    assert result["last_start_time"] == 5000
    assert result["last_end_time"] == 200000
    assert result["total_tokens"] == 14
    assert rootless_counts(rows) == {5000: (1, 1)}


def test_a_child_of_a_rooted_trace_is_no_turn_and_a_trace_without_an_id_none():
    rows = [run(3), run(4, parent=str(UUID(int=3)), thread="chat")]
    assert threads(rows) == {}
    assert threads([traced(5, 6, parent=str(UUID(int=99)))]) == {}


class Pages:
    """A driver that answers the traces query with fixed pages."""

    def __init__(self, *pages):
        self.pages = list(pages)
        self.bodies = []

    def api(self, method, path, workspace, body):
        assert (method, path) == ("POST", "/api/v1/traces/query")
        self.bodies.append(dict(body))
        return SimpleNamespace(status=200, body=self.pages.pop(0))


def summary(trace, **fields):
    return {
        "trace_id": str(UUID(int=trace)),
        "head_run_id": str(UUID(int=5)),
        "project_id": str(UUID(int=2)),
        "start_time": "1970-01-01T00:00:00.005Z",
        "root_state": "awaiting",
        "remote_parent": False,
        "thread_id": None,
        "status": None,
        "end_time": None,
        "latency_ms": None,
        "run_count": 1,
        "error_run_count": 0,
        "first_token_time": None,
        "last_received_at": "1970-01-01T00:00:00.000001Z",
        "total_tokens": None,
        "total_cost": None,
        **fields,
    }


def failures(*pages):
    found = []

    def check(_layer, expected, observed, label):
        if expected != observed:
            found.append(label)

    rows = [traced(5, 6, parent=str(UUID(int=99)))]
    rows[0].values["total_tokens"] = None
    driver = Pages(*pages)
    check_traces(driver, check, "w", "p", rows, {})
    return found, driver


def test_the_traces_check_follows_cursors_and_refuses_a_child_outcome():
    empty = {"items": [], "next_cursor": "next"}
    found, driver = failures(empty, {"items": [summary(6)], "next_cursor": None})
    assert found == []
    assert driver.bodies[1]["cursor"] == "next"
    found, _ = failures({"items": [summary(6, status="success")], "next_cursor": None})
    assert found == ["RL-015 trace summary"]
    found, _ = failures({"items": [summary(6), summary(7)], "next_cursor": None})
    assert "RL-015 trace membership" in found
