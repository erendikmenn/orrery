from decimal import Decimal
from uuid import UUID

import pytest

from orrery_oracle.model.events import Envelope, Identity, make_event
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7
from orrery_oracle.model.merge import merge
from orrery_oracle.model.rollup import RollupPolicy, rollup, totals, trace_summary

T = 1_798_000_000_000_000


def run(index, parent=None, *, workspace=1, trace=1, kind="chain", **fields):
    identity = Identity(UUID(int=workspace), UUID(int=2), UUID(int=trace), UUID(int=index), T)
    env = Envelope(uuid7(T // 1000, index), T, identity.workspace_id, index, 1)
    values = {
        "run_type": kind,
        "parent_run_id": str(UUID(int=parent)) if parent else None,
        **fields,
    }
    return merge([make_event(identity, env, 0, "start", "langsmith", values)])


def test_model_only_root_subtree_orphan_and_tenant_isolation():
    root = run(1, total_tokens=999, total_cost=Decimal(999))
    branch = run(2, 1)
    llm = run(3, 2, kind="llm", total_tokens=10, total_cost=Decimal("0.1"))
    embedding = run(4, 2, kind="embedding", total_tokens=5, total_cost=Decimal("0.2"))
    orphan = run(5, 99, kind="llm", total_tokens=7)
    foreign = run(6, 2, workspace=2, kind="llm", total_tokens=500)
    other_trace = run(7, 2, trace=2, kind="llm", total_tokens=600)
    rows = [root, branch, llm, embedding, orphan, foreign, other_trace]
    assert rollup(root, rows)["total_tokens"] == 22
    assert rollup(root, rows)["total_cost"] == Decimal("0.3")
    assert rollup(branch, rows)["total_tokens"] == 15
    assert rollup(llm, rows)["total_tokens"] == 10
    assert root.values["total_tokens"] == 999  # Read rollup never mutates stored own usage.
    assert totals([root])["total_tokens"] is None
    assert totals([run(8, kind="llm", total_tokens=0)])["total_tokens"] == 0


def test_dotted_order_names_missing_ancestors():
    root, branch = run(1), run(2, 1)
    dotted = build_dotted_order(tuple(Segment(T, UUID(int=i)) for i in (1, 2, 99, 3)))
    child = run(3, 99, kind="llm", total_tokens=4, dotted_order=dotted)
    assert rollup(branch, [root, branch, child])["total_tokens"] == 4
    assert rollup(root, [root, branch, child])["total_tokens"] == 4


def test_parent_walk_limit_and_root_not_subject_to_run_cap():
    rows = [run(1)] + [run(i, i - 1) for i in range(2, 515)]
    rows.append(run(515, 514, kind="llm", total_tokens=1))
    assert rollup(rows[1], rows)["total_tokens"] is None  # 513 hops to run 2.
    assert rollup(rows[2], rows)["total_tokens"] == 1  # 512 hops to run 3.
    assert rollup(rows[0], rows, RollupPolicy(subtree_run_limit=3))["total_tokens"] == 1
    assert rollup(rows[2], rows, RollupPolicy(subtree_run_limit=3))["total_tokens"] is None


def test_cycles_and_conflicting_ids_are_spec_gaps():
    one, two = run(1, 2), run(2, 1, kind="llm", total_tokens=1)
    with pytest.raises(ValueError, match="cycle"):
        rollup(one, [one, two])
    with pytest.raises(ValueError, match="resolved row"):
        rollup(one, [one, one])


def test_a_rootless_summary_keeps_its_outcome_unknown_and_totals_every_run():
    first = run(2, 99, kind="llm", total_tokens=17_494, end_time=T + 1)
    second = run(3, 99, kind="llm", total_tokens=17_591, error="boom")
    summary = trace_summary([first, second], T)
    assert summary["head_run_id"] == str(UUID(int=2))
    assert summary["root_state"] == "awaiting"
    assert summary["status"] is None
    assert summary["end_time"] is None
    assert summary["latency_ms"] is None
    assert summary["run_count"] == 2
    assert summary["error_run_count"] == 1
    # A head with its trace's totals on top of its own would show 52,676.
    assert summary["total_tokens"] == 35_085
    rooted = trace_summary([first, second, run(99, end_time=T + 5)], T)
    assert rooted["head_run_id"] == str(UUID(int=99))
    assert rooted["root_state"] == "present"
    assert rooted["status"] == "success"
    assert rooted["end_time"] == T + 5
