"""Leased jobs and how a handler reports failure."""

from __future__ import annotations

import datetime
from dataclasses import dataclass, field
from typing import Any


class JobError(Exception):
    """A job attempt failed. The message is kept as the job's
    ``last_error``: never put a secret or payload content in it."""

    retryable: bool = False
    retry_after: float | None = None
    cause: str = "job"


class RetryableError(JobError):
    """Another attempt may succeed (a provider 429 or 5xx, a timeout)."""

    retryable = True

    def __init__(self, message: str, retry_after: float | None = None) -> None:
        super().__init__(message)
        self.retry_after = retry_after


class OrreryUnavailableError(RetryableError):
    """orrery itself could not answer the job's call: it answered 503 or 429,
    timed out or was unreachable. The worker reports the lease's end as
    ``orrery_unavailable``, which requeues the job without consuming an
    attempt (ADR 0039)."""

    cause = "orrery_unavailable"


class FatalError(JobError):
    """Another attempt will not help (an invalid request, a refused key)."""

    retryable = False


class PersistenceError(JobError):
    """A failed job could not persist its feedback or trace. Keep the
    primary failure's attempt charge and retry policy, and report the
    incomplete write explicitly without exposing response bodies."""

    def __init__(self, primary: JobError, operation: str, failure: Exception) -> None:
        super().__init__(f"{primary}; could not persist {operation} ({type(failure).__name__})")
        self.primary = primary
        self.retryable = primary.retryable
        self.retry_after = primary.retry_after
        self.cause = primary.cause

    @classmethod
    def for_primary(cls, primary: JobError, operation: str, failure: Exception) -> PersistenceError:
        """Keep the existing exception-family contract as well as its policy."""
        if primary.cause == "orrery_unavailable":
            return UnavailablePersistenceError(primary, operation, failure)
        if primary.retryable:
            return RetryablePersistenceError(primary, operation, failure)
        return FatalPersistenceError(primary, operation, failure)


class FatalPersistenceError(PersistenceError, FatalError):
    """An incomplete write after a terminal evaluation failure."""


class RetryablePersistenceError(PersistenceError, RetryableError):
    """An incomplete write after a charged, retryable evaluation failure."""


class UnavailablePersistenceError(PersistenceError, OrreryUnavailableError):
    """An incomplete write after an uncharged orrery availability failure."""


@dataclass(frozen=True)
class LeasedJob:
    """A job of a lease response."""

    id: str
    workspace_id: str
    kind: str
    payload: dict[str, Any]
    attempt: int
    """The lease's number, its epoch (fences heartbeats and completions)."""
    idempotency_key: str
    locked_until: datetime.datetime | None
    job_key: str = field(repr=False)
    """The job key: a bearer secret for this lease. Never log it."""
    max_attempts: int = 1
    """The attempts the job may consume: the lease is its last when
    :attr:`consumed` reaches it."""
    charged_attempts: int | None = None
    """The attempts the job consumed, this lease's included (ADR 0039):
    ``attempt`` less the leases that ended because orrery could not answer.
    An older server sends none; see :attr:`consumed`."""
    first_leased_at: datetime.datetime | None = None
    """When the job was first leased (every attempt's evaluator run starts
    then)."""

    @property
    def consumed(self) -> int:
        """The attempts the job consumed, this lease's included: what the
        server says, else (an older server) the lease's number."""
        return self.attempt if self.charged_attempts is None else self.charged_attempts

    @classmethod
    def from_json(cls, data: dict[str, Any]) -> LeasedJob:
        """A job of the ``LeasedJob`` schema."""
        locked = data.get("locked_until")
        first = data.get("first_leased_at")
        return cls(
            id=str(data["id"]),
            workspace_id=str(data["workspace_id"]),
            kind=str(data["kind"]),
            payload=dict(data.get("payload") or {}),
            attempt=int(data["attempts"]),
            idempotency_key=str(data["idempotency_key"]),
            locked_until=datetime.datetime.fromisoformat(locked) if locked else None,
            job_key=str(data["job_key"]),
            max_attempts=int(data.get("max_attempts") or 1),
            charged_attempts=(
                int(data["charged_attempts"]) if data.get("charged_attempts") is not None else None
            ),
            first_leased_at=datetime.datetime.fromisoformat(first) if first else None,
        )
