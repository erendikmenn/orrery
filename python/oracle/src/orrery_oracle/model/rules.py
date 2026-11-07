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
    """A head of a rootless trace is no root: only an explicit filter reaches it.

    Spec: data-model.md#11-datasets-examples-and-experiments
    Spec: data-model.md#57-traces-without-a-root
    """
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


@dataclass
class RuleTargetModel:
    """A rule around its target's deletion; races are linearized to one order.

    Spec: data-model.md#121-deletion-fences-and-retained-history
    """

    enabled: bool = True
    target_live: bool = True
    backfill: str | None = None
    stop_reason: str | None = None

    def start_backfill(self) -> int:
        """Spec: data-model.md#121-deletion-fences-and-retained-history"""
        if not self.target_live:
            return 404
        self.backfill = "running"
        self.stop_reason = None
        return 202

    def finish_backfill(self) -> None:
        """Spec: data-model.md#121-deletion-fences-and-retained-history"""
        self.backfill = "done"

    def delete_target(self) -> None:
        """Spec: data-model.md#121-deletion-fences-and-retained-history"""
        self.target_live = False
        self.enabled = False
        if self.backfill == "running":
            self.backfill = "done"
            self.stop_reason = "target_deleted"

    def enable(self) -> int:
        """Spec: data-model.md#121-deletion-fences-and-retained-history"""
        if not self.target_live:
            return 404
        self.enabled = True
        return 200

    def retarget(self) -> None:
        """A live target admits the rule again; the old reason stays until a backfill.

        Spec: data-model.md#121-deletion-fences-and-retained-history
        """
        self.target_live = True
