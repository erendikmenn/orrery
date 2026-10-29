"""Model-run contributions only: parent chains never double count copied usage."""

from collections.abc import Iterable
from dataclasses import dataclass
from decimal import Decimal, localcontext
from uuid import UUID

from .canonical import Json
from .ids import parse_dotted_order
from .merge import MergedRun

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
