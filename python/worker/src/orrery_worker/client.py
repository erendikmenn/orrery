"""The worker API client (``/api/v1/worker/jobs/...``, worker token).

Every call is fenced by the lease (the worker id and the attempt): a
:class:`LeaseLost` means the lease ended (it expired and the job went to
another attempt, or the job was cancelled), so the worker stops working on
the job. :class:`TransientError` covers what a later retry may fix: the
server is unavailable, overloaded or unreachable.
"""

from __future__ import annotations

import datetime
from typing import Any

import httpx

from orrery_worker.jobs import LeasedJob


class WorkerApiError(Exception):
    """A worker API call failed; the message holds the status and the
    server's error code, never a request body."""


class Unauthorized(WorkerApiError):
    """The worker token was refused (revoked, or not a worker token)."""


class LeaseLost(WorkerApiError):
    """The lease is no longer current."""


class TransientError(WorkerApiError):
    """The server is unavailable or overloaded; retry after a while."""

    def __init__(self, message: str, retry_after: float | None = None) -> None:
        super().__init__(message)
        self.retry_after = retry_after


def _retry_after(response: httpx.Response) -> float | None:
    value = response.headers.get("retry-after")
    try:
        return float(value) if value is not None else None
    except ValueError:
        return None


def _error_code(response: httpx.Response) -> str:
    try:
        body = response.json()
    except ValueError:
        return "unknown"
    error = body.get("error") if isinstance(body, dict) else None
    return str(error.get("code", "unknown")) if isinstance(error, dict) else "unknown"


def raise_for(response: httpx.Response) -> None:
    """Raises the error a non-2xx worker API response stands for."""
    status = response.status_code
    if status < 300:
        return
    message = f"the worker API answered {status} ({_error_code(response)})"
    if status == 401:
        raise Unauthorized(message)
    if status == 409:
        raise LeaseLost(message)
    if status in (429, 502, 503, 504) or status >= 500:
        raise TransientError(message, _retry_after(response))
    raise WorkerApiError(message)


class WorkerClient:
    """Calls the worker API with the worker token."""

    def __init__(
        self,
        api: str,
        token: str,
        worker_id: str,
        *,
        timeout: float = 30.0,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self._worker_id = worker_id
        self._timeout = timeout
        self._http = httpx.AsyncClient(
            base_url=f"{api}/worker/jobs",
            headers={"Authorization": f"Bearer {token}"},
            timeout=timeout,
            transport=transport,
        )

    async def aclose(self) -> None:
        """Closes the connection pool."""
        await self._http.aclose()

    async def _post(self, path: str, body: dict[str, Any], timeout: float) -> Any:
        try:
            response = await self._http.post(path, json=body, timeout=timeout)
        except httpx.TransportError as error:
            reason = type(error).__name__
            raise TransientError(f"the worker API is unreachable ({reason})") from None
        raise_for(response)
        return response.json()

    async def lease(
        self, kinds: list[str], max_jobs: int, wait_seconds: int, lease_seconds: int
    ) -> list[LeasedJob]:
        """Leases up to ``max_jobs`` jobs of ``kinds``, long-polling up to
        ``wait_seconds``."""
        body = {
            "worker_id": self._worker_id,
            "kinds": kinds,
            "max_jobs": max_jobs,
            "wait_seconds": wait_seconds,
            "lease_seconds": lease_seconds,
        }
        answer = await self._post("lease", body, self._timeout + wait_seconds)
        return [LeasedJob.from_json(job) for job in answer["jobs"]]

    async def heartbeat(self, job: LeasedJob, extend_seconds: int) -> datetime.datetime:
        """Extends ``job``'s lease; returns its new expiry."""
        body = {
            "worker_id": self._worker_id,
            "attempt": job.attempt,
            "extend_seconds": extend_seconds,
        }
        answer = await self._post(f"{job.id}/heartbeat", body, self._timeout)
        return datetime.datetime.fromisoformat(answer["locked_until"])

    async def complete(self, job: LeasedJob, result: dict[str, Any]) -> None:
        """Ends ``job``'s lease with ``result``."""
        body = {"worker_id": self._worker_id, "attempt": job.attempt, "result": result}
        await self._post(f"{job.id}/complete", body, self._timeout)

    async def fail(
        self,
        job: LeasedJob,
        error: str,
        retryable: bool,
        retry_after: float | None = None,
        cause: str = "job",
    ) -> None:
        """Ends ``job``'s lease with a failure (queued again later when
        ``retryable`` and it has attempts left). ``cause`` is ``job``, the
        job's own failure, or ``orrery_unavailable``: orrery could not
        answer, which requeues the job without consuming an attempt."""
        body: dict[str, Any] = {
            "worker_id": self._worker_id,
            "attempt": job.attempt,
            "error": error[:2048] or "the job failed",
            "retryable": retryable,
        }
        if cause != "job":
            body["cause"] = cause
        if retry_after is not None:
            body["retry_after_seconds"] = max(0, min(3600, round(retry_after)))
        await self._post(f"{job.id}/fail", body, self._timeout)
