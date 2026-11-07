"""Model-run contributions only: parent chains never double count copied usage."""

from collections.abc import Iterable
from dataclasses import dataclass
from decimal import Decimal, localcontext
from uuid import UUID

from .canonical import Json
from .ids import parse_dotted_order
from .merge import (
    MergedRun,
    head_of,
    remote_parent,
    root_state,
    select_identities,
    trace_thread,
)

FIELDS = (
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "prompt_cost",
    "completion_cost",
    "total_cost",
)


@dataclass(frozen=True)
class RollupPolicy:
    """Spec: langsmith-compat.md#91-token-and-cost-rollups"""

    parent_limit: int = 512
    subtree_run_limit: int = 50000


DEFAULT_POLICY = RollupPolicy()


def totals(runs: Iterable[MergedRun]) -> dict[str, Json]:
    """Sum known fields of llm/embedding runs; absent contributions remain null.

    Spec: data-model.md#9-tokens-and-cost
    Spec: langsmith-compat.md#91-token-and-cost-rollups
    """
    result: dict[str, Json] = dict.fromkeys(FIELDS)
    with localcontext() as context:
        context.prec = 80
        for run in runs:
            if run.values.get("run_type") not in ("llm", "embedding"):
                continue
            for field in FIELDS:
                value = run.values.get(field)
                if value is None:
                    continue
                if isinstance(value, bool) or not isinstance(value, int | Decimal):
                    raise ValueError("rollups require exact integer or Decimal values")
                previous = result[field]
                assert previous is None or isinstance(previous, int | Decimal)
                result[field] = value if previous is None else previous + value
    return result


def rollup(
    run: MergedRun, runs: Iterable[MergedRun], policy: RollupPolicy = DEFAULT_POLICY
) -> dict[str, Json]:
    """Roots include every trace model run, even orphans beyond the subtree read cap.

    Callers pass the chosen row per run id; conflicting identities are a spec gap.
    Spec: langsmith-compat.md#91-token-and-cost-rollups
    """
    if policy.parent_limit < 0 or policy.subtree_run_limit < 1:
        raise ValueError("invalid rollup limits")
    trace = [
        row
        for row in runs
        if row.identity.workspace_id == run.identity.workspace_id
        and row.identity.trace_id == run.identity.trace_id
    ]
    by_id: dict[UUID, MergedRun] = {}
    for row in trace:
        if row.identity.run_id in by_id:
            raise ValueError("rollup requires one resolved row per run id")
        by_id[row.identity.run_id] = row
    if run.values.get("parent_run_id") is None:
        return totals(trace)
    limited = sorted(trace, key=lambda row: row.identity.run_id.bytes)[: policy.subtree_run_limit]
    by_id = {row.identity.run_id: row for row in limited}
    contributions = []
    for candidate in limited:
        ancestors = {candidate.identity.run_id}
        dotted = candidate.values.get("dotted_order")
        if isinstance(dotted, str):
            ancestors.update(part.run_id for part in parse_dotted_order(dotted))
        else:
            parent = candidate.values.get("parent_run_id")
            for _ in range(policy.parent_limit):
                if not isinstance(parent, str):
                    break
                parent_id = UUID(parent)
                if parent_id in ancestors:
                    raise ValueError("spec gap: cycle in rollup parent chain")
                ancestors.add(parent_id)
                previous = by_id.get(parent_id)
                parent = previous.values.get("parent_run_id") if previous else None
        if run.identity.run_id in ancestors:
            contributions.append(candidate)
    return totals(contributions)


def trace_summary(trace: Iterable[MergedRun], now_us: int) -> dict[str, Json]:
    """A trace's facts: a rootless trace's outcome is unknown, never a child's.

    Spec: data-model.md#57-traces-without-a-root
    """
    rows = list(select_identities(trace).values())
    head = head_of(rows)
    if head is None:
        raise ValueError("a trace has at least one run")
    rooted = bool(head.derived["is_root"])
    aggregate = totals(rows)
    first_tokens = [
        row.values["first_token_time"] for row in rows if row.values.get("first_token_time")
    ]
    received = [row.derived["last_received_at"] for row in rows]
    return {
        "head_run_id": str(head.identity.run_id),
        "project_id": str(head.identity.project_id),
        "start_time": head.identity.start_us,
        "root_state": root_state(rows, now_us),
        "remote_parent": remote_parent(rows),
        "thread_id": head.values.get("thread_id") if rooted else trace_thread(rows),
        "status": head.derived["status"] if rooted else None,
        "end_time": head.values.get("end_time") if rooted else None,
        "latency_ms": head.derived["latency_ms"] if rooted else None,
        "run_count": len(rows),
        "error_run_count": sum(row.derived["status"] == "error" for row in rows),
        "first_token_time": min(first_tokens, default=None),  # type: ignore[type-var]
        "last_received_at": max(received),  # type: ignore[type-var]
        "total_tokens": aggregate["total_tokens"],
        "total_cost": aggregate["total_cost"],
    }
