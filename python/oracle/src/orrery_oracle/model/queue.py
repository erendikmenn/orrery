"""Queue transition model; predicts outcomes, never a database lease schedule."""

from dataclasses import dataclass

TERMINAL = ("succeeded", "failed", "cancelled")


@dataclass
class JobModel:
    """Spec: data-model.md#12-postgres-schema"""

    status: str = "queued"
    attempts: int = 0
    max_attempts: int = 3
    worker: str | None = None
    # Why a dependency's deletion ended or will end this job.
    dependency: str | None = None
    # The outcome a compacted job's receipt keeps.
    outcome: str | None = None

    def compact(self, *, before_cutoff: bool, runner_before_cutoff: bool | None = None) -> bool:
        """Removes terminal detail past the retention period; the receipt stays.

        `before_cutoff`: the job finished strictly before the cutoff.
        `runner_before_cutoff`: None for a job of no experiment runner, else
        whether its runner is not running and itself finished strictly
        before the cutoff. Returns whether the job was compacted.

        Spec: data-model.md#122-terminal-job-retention
        """
        if self.status not in TERMINAL or not before_cutoff or runner_before_cutoff is False:
            return False
        self.outcome, self.status, self.worker = self.status, "compacted", None
        return True

    def detail(self) -> int:
        """The status of `GET /jobs/{job_id}`: its detail is gone once compacted.

        Spec: data-model.md#122-terminal-job-retention
        """
        return 404 if self.status == "compacted" else 200

    def enqueue_again(self) -> bool:
        """Whether enqueueing the job's key again creates a job: never, compacted or not.

        Spec: data-model.md#122-terminal-job-retention
        """
        return False

    def fence(self, reason: str, *, target: bool = False) -> None:
        """A dependency's deletion: queued work ends, a leased job may finish.

        A runner's target fails, as its experiment counts it; other work is
        cancelled. Either way the job can no longer be retried.

        Spec: data-model.md#121-deletion-fences-and-retained-history
        """
        self.dependency = reason
        if self.status == "queued":
            self.status = "failed" if target else "cancelled"

    def lease(self, worker: str) -> None:
        """Spec: data-model.md#12-postgres-schema"""
        if self.status != "queued":
            raise ValueError("ineligible")
        self.status = "leased"
        self.attempts += 1
        self.worker = worker

    def transition(
        self, action: str, *, worker: str = "", attempt: int = 0, retryable: bool = False
    ) -> int:
        """Fenced failures return 409 without modifying model state.

        A compacted job is 409 to retry and unknown (404) to every other
        transition.

        Spec: data-model.md#12-postgres-schema
        Spec: data-model.md#122-terminal-job-retention
        """
        if self.status == "compacted":
            return 409 if action == "retry" else 404
        if action == "retry":
            if self.status not in ("failed", "cancelled") or self.dependency:
                return 409
            self.max_attempts = self.attempts + 3
            self.status = "queued"
        elif action == "cancel":
            if self.status not in ("queued", "leased"):
                return 409
            self.status = "cancelled"
        else:
            if self.status != "leased" or attempt != self.attempts or worker != self.worker:
                return 409
            if action == "complete":
                self.status = "succeeded"
            elif action in ("fail", "expire"):
                again = retryable and self.attempts < self.max_attempts and not self.dependency
                self.status = "queued" if again else "failed"
            elif action != "heartbeat":
                raise ValueError("unknown transition")
        if self.status != "leased":
            self.worker = None
        return 200


def backoff_bounds(attempt: int, retry_after: int = 0) -> tuple[float, float]:
    """Equal jitter, capped exponential, and a provider delay capped at one hour.

    Spec: data-model.md#12-postgres-schema
    """
    cap = min(900, 2 ** max(0, attempt - 1))
    delay = min(3600, max(0, retry_after))
    return max(cap / 2, delay), max(cap, delay)
