"""Hand-computed counts and interpolation from OpenAPI StatsBucket."""

from decimal import Decimal
from uuid import UUID

from orrery_oracle_live.aggregates import quantile, stats, threads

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
