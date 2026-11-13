"""The worker's lease loop.

The worker leases jobs of the kinds it runs while it has free slots
(``concurrency``), long-polling the worker API; each job runs in a task
with a heartbeat that extends its lease every third of the lease, and ends
with a completion or a failure (retryable or not). A lease that ends under
the job (expired, cancelled: the heartbeat gets 409) cancels the job's
task. Transient worker API errors back off exponentially with jitter.

Shutdown (``stop`` set): no new leases; jobs in flight get
``shutdown_grace_seconds`` to finish, then are cancelled and failed as
retryable, which releases them for another worker at once.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import random
from collections.abc import Awaitable, Callable
from typing import Any

import httpx

from orrery_worker.client import (
    LeaseLost,
    TransientError,
    Unauthorized,
    WorkerApiError,
    WorkerClient,
)
from orrery_worker.jobs import JobError, LeasedJob, OrreryUnavailableError
from orrery_worker.llm import ProxyProvider
from orrery_worker.registry import JobContext, Registry
from orrery_worker.settings import Settings

log = logging.getLogger("orrery_worker.runtime")

#: What a released job's failure says.
SHUTDOWN_ERROR = "the worker shut down before finishing the job"


class _Borrowed(httpx.AsyncBaseTransport):
    """A transport shared with other clients: closing the client that
    borrows it leaves it open (its owner closes it)."""

    def __init__(self, inner: httpx.AsyncBaseTransport) -> None:
        self._inner = inner

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        return await self._inner.handle_async_request(request)

    async def aclose(self) -> None:
        return None


class Backoff:
    """Exponential backoff with full jitter, from ``base`` to ``cap``
    seconds."""

    def __init__(self, base: float = 1.0, cap: float = 30.0) -> None:
        self.base = base
        self.cap = cap
        self.failures = 0

    def next(self, at_least: float | None = None) -> float:
        """The next delay (at least ``at_least``, a server's Retry-After)."""
        self.failures += 1
        ceiling = min(self.cap, self.base * 2 ** (self.failures - 1))
        delay = random.uniform(ceiling / 2, ceiling)
        return max(delay, min(at_least or 0.0, self.cap))

    def reset(self) -> None:
        """Back to the first delay."""
        self.failures = 0


class Worker:
    """Leases and runs jobs until stopped."""

    def __init__(
        self,
        settings: Settings,
        registry: Registry,
        *,
        client: WorkerClient | None = None,
        transport: httpx.AsyncBaseTransport | None = None,
        sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
    ) -> None:
        self.settings = settings
        self.registry = registry
        self.client = client or WorkerClient(
            settings.api,
            settings.token,
            settings.worker_id,
            timeout=settings.http_timeout_seconds,
            transport=transport,
        )
        # The connections of the jobs' own calls (the LLM proxy and the
        # orrery API with job keys): one pool, no default credentials. Each
        # job's API client borrows it, so closing that client leaves the
        # pool open for the jobs still running; the worker closes it.
        self._transport = transport or httpx.AsyncHTTPTransport()
        self.http = httpx.AsyncClient(
            timeout=settings.llm_timeout_seconds, transport=self._transport
        )
        self._sleep = sleep
        self._running: dict[asyncio.Task[None], LeasedJob] = {}
        self._stopping = False
        self.kinds = list(settings.kinds or registry.kinds)
        unknown = [kind for kind in self.kinds if registry.handler(kind) is None]
        if unknown:
            raise ValueError(f"no handler for the kinds {', '.join(unknown)}")
        if not self.kinds:
            raise ValueError("the worker has no job kinds to run")

    def _extra(self, job: LeasedJob, **fields: Any) -> dict[str, Any]:
        return {
            "worker_id": self.settings.worker_id,
            "job_id": job.id,
            "kind": job.kind,
            "attempt": job.attempt,
            **fields,
        }

    async def run(self, stop: asyncio.Event) -> None:
        """Leases and runs jobs until ``stop`` is set, then drains."""
        backoff = Backoff()
        stopped = asyncio.ensure_future(stop.wait())
        log.info(
            "worker started",
            extra={"worker_id": self.settings.worker_id, "jobs": ",".join(self.kinds)},
        )
        try:
            while not stop.is_set():
                free = self.settings.concurrency - len(self._running)
                if free <= 0:
                    await asyncio.wait(
                        {stopped, *self._running}, return_when=asyncio.FIRST_COMPLETED
                    )
                    continue
                leasing = asyncio.ensure_future(
                    self.client.lease(
                        self.kinds,
                        free,
                        self.settings.wait_seconds,
                        self.settings.lease_seconds,
                    )
                )
                await asyncio.wait({stopped, leasing}, return_when=asyncio.FIRST_COMPLETED)
                if stop.is_set():
                    leasing.cancel()
                    with contextlib.suppress(asyncio.CancelledError, Exception):
                        await leasing
                    break
                try:
                    jobs = leasing.result()
                except (TransientError, Unauthorized) as error:
                    delay = backoff.next(getattr(error, "retry_after", None))
                    level = logging.ERROR if isinstance(error, Unauthorized) else logging.WARNING
                    log.log(
                        level,
                        "leasing failed; retrying",
                        extra={"error": str(error), "retry_in_s": round(delay, 2)},
                    )
                    await self._pause(stop, delay)
                    continue
                backoff.reset()
                for job in jobs:
                    task = asyncio.create_task(self._run_job(job))
                    self._running[task] = job
                    task.add_done_callback(self._running.pop)
        finally:
            stopped.cancel()
            await self._drain()
            await self.http.aclose()
            await self.client.aclose()
            log.info("worker stopped", extra={"worker_id": self.settings.worker_id})

    async def _pause(self, stop: asyncio.Event, seconds: float) -> None:
        """Sleeps ``seconds``, or until stopped."""
        with contextlib.suppress(TimeoutError):
            await asyncio.wait_for(stop.wait(), timeout=seconds)

    async def _drain(self) -> None:
        """Lets jobs in flight finish within the grace, then releases the
        rest."""
        self._stopping = True
        if not self._running:
            return
        log.info(
            "waiting for jobs in flight",
            extra={"in_flight": len(self._running), "worker_id": self.settings.worker_id},
        )
        tasks = set(self._running)
        _, pending = await asyncio.wait(tasks, timeout=self.settings.shutdown_grace_seconds)
        for task in pending:
            task.cancel()
        if pending:
            await asyncio.wait(pending)

    async def _run_job(self, job: LeasedJob) -> None:
        handler = self.registry.handler(job.kind)
        if handler is None:  # pragma: no cover - only known kinds are leased
            await self._report(job, self.client.fail, job, f"no handler for {job.kind}", False)
            return
        api = httpx.AsyncClient(
            base_url=self.settings.api,
            headers={"x-api-key": job.job_key},
            timeout=self.settings.http_timeout_seconds,
            transport=_Borrowed(self._transport),
        )
        context = JobContext(
            job=job,
            llm=ProxyProvider(self.http, self.settings.llm_base_url, job.job_key),
            api=api,
            url=self.settings.url,
        )
        work = asyncio.ensure_future(handler(context))
        heartbeat = asyncio.ensure_future(self._heartbeat(job, work))
        log.info("job started", extra=self._extra(job))
        try:
            result = await work
        except asyncio.CancelledError:
            if work.cancelled() and not self._stopping:
                # The heartbeat cancelled it: the lease is gone.
                log.warning("job abandoned: its lease ended", extra=self._extra(job))
                return
            log.info("releasing job: the worker is shutting down", extra=self._extra(job))
            await asyncio.shield(self._report(job, self.client.fail, job, SHUTDOWN_ERROR, True, 0))
            raise
        except JobError as error:
            log.info(
                "job failed",
                extra=self._extra(job, retryable=error.retryable, error=str(error)),
            )
            report: tuple[Any, ...] = (job, str(error), error.retryable, error.retry_after)
            if isinstance(error, OrreryUnavailableError):
                # orrery could not answer: no attempt consumed (ADR 0039).
                report = (*report, "orrery_unavailable")
            await self._report(job, self.client.fail, *report)
        except Exception as error:
            # The message may quote payload content: report the type only.
            message = f"the job's handler failed ({type(error).__name__})"
            log.exception("job failed unexpectedly", extra=self._extra(job, retryable=True))
            await self._report(job, self.client.fail, job, message, True)
        else:
            try:
                await self._report(job, self.client.complete, job, result)
            except WorkerApiError as error:
                # _report handles transient errors and lease loss. A
                # permanent rejection must become a clear terminal failure.
                message = f"job completion rejected: {error}"
                log.info("job failed", extra=self._extra(job, retryable=False, error=message))
                await self._report(job, self.client.fail, job, message, False)
            else:
                log.info("job succeeded", extra=self._extra(job))
        finally:
            heartbeat.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await heartbeat
            await api.aclose()

    async def _heartbeat(self, job: LeasedJob, work: asyncio.Future[Any]) -> None:
        """Extends the lease every third of it; cancels the job when the
        lease ends."""
        interval = max(1.0, self.settings.lease_seconds / 3)
        while True:
            await self._sleep(interval)
            try:
                await self.client.heartbeat(job, self.settings.lease_seconds)
            except LeaseLost:
                work.cancel()
                return
            except (TransientError, Unauthorized) as error:
                log.warning(
                    "a heartbeat failed; trying again", extra=self._extra(job, error=str(error))
                )

    async def _report(
        self, job: LeasedJob, call: Callable[..., Awaitable[None]], *args: Any
    ) -> None:
        """Reports a job's end, retrying transient errors while the lease
        may still be current; a lost lease ends the job here."""
        backoff = Backoff(base=0.5, cap=10.0)
        for _ in range(6):
            try:
                await call(*args)
                return
            except LeaseLost:
                log.warning(
                    "the job's lease ended before its end was reported", extra=self._extra(job)
                )
                return
            except (TransientError, Unauthorized) as error:
                delay = backoff.next(getattr(error, "retry_after", None))
                log.warning(
                    "reporting a job's end failed; retrying",
                    extra=self._extra(job, error=str(error), retry_in_s=round(delay, 2)),
                )
                await self._sleep(delay)
        log.error("the job's end could not be reported", extra=self._extra(job))
