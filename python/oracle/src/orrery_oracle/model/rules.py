"""Rule eligibility and sampling: D6/IO G5's exact byte/arithmetic policy."""

import hashlib
from dataclasses import dataclass
from uuid import UUID


def sampled(rule: UUID, run: UUID, rate: float) -> bool:
    """Spec: data-model.md#11-datasets-examples-and-experiments"""
    if not 0 <= rate <= 1:
        raise ValueError("sampling rate")
    digest = hashlib.sha256(b"orrery/rule-sample/v1" + rule.bytes + run.bytes).digest()
    return rate == 1 or float(int.from_bytes(digest[:8], "big")) / 2**64 < rate


@dataclass(frozen=True)
class RuleRun:
    """Spec: data-model.md#11-datasets-examples-and-experiments"""

    identity: UUID
    ended: bool = True
    root: bool = True
    job_written: bool = False
    matches: bool = True


def expected_jobs(
    rule: UUID,
    evaluator: UUID,
    runs: list[RuleRun],
    rate: float,
    *,
    explicit_filter: bool = False,
    enabled: bool = True,
) -> set[str]:
    """Spec: data-model.md#11-datasets-examples-and-experiments"""
    return {
        f"rule:{rule}:run:{run.identity}:evaluator:{evaluator}"
        for run in runs
        if enabled
        and run.ended
        and not run.job_written
        and run.matches
        and (explicit_filter or run.root)
        and sampled(rule, run.identity, rate)
    }
