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


class RetryableError(JobError):
    """Another attempt may succeed (a provider 429 or 5xx, a timeout)."""

    retryable = True

    def __init__(self, message: str, retry_after: float | None = None) -> None:
        super().__init__(message)
        self.retry_after = retry_after


class FatalError(JobError):
    """Another attempt will not help (an invalid request, a refused key)."""

    retryable = False


@dataclass(frozen=True)
class LeasedJob:
    """A job of a lease response."""

    id: str
    workspace_id: str
    kind: str
    payload: dict[str, Any]
    attempt: int
    """The lease's attempt number (fences heartbeats and completions)."""
    idempotency_key: str
    locked_until: datetime.datetime | None
    job_key: str = field(repr=False)
    """The job key: a bearer secret for this lease. Never log it."""
    max_attempts: int = 1
    """The leases the job may have: the lease is its last when ``attempt``
    reaches it."""
    first_leased_at: datetime.datetime | None = None
    """When the job was first leased (every attempt's evaluator run starts
    then)."""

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
            first_leased_at=datetime.datetime.fromisoformat(first) if first else None,
        )
