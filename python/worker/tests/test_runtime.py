import asyncio
import logging
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY, TOKEN, FakeOrrery, chat_ok, job

from orrery_worker.jobs import FatalError, LeasedJob, RetryableError
from orrery_worker.registry import JobContext, Registry, default_registry
from orrery_worker.runtime import SHUTDOWN_ERROR, Backoff, Worker
from orrery_worker.settings import Settings

# Async tests run on asyncio through anyio's pytest plugin (httpx's
# dependency), so the suite needs no async test plugin of its own.
pytestmark = pytest.mark.anyio

SETTINGS = Settings(
    url="http://orrery",
    token=TOKEN,
    worker_id="w1",
    concurrency=2,
    lease_seconds=60,
    wait_seconds=0,
    shutdown_grace_seconds=0,
)


async def quick(seconds: float) -> None:
    await asyncio.sleep(0)


async def run_until(worker: Worker, done: Any, timeout: float = 5.0) -> None:
    """Runs ``worker`` until ``done()`` holds, then stops it."""
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(timeout):
        while not done():
            await asyncio.sleep(0.01)
    stop.set()
    async with asyncio.timeout(timeout):
        await running


def registry(handler: Any) -> Registry:
    registry = Registry()
    registry.register("credential_check", handler)
    return registry


async def test_a_leased_job_runs_and_completes_through_the_proxy() -> None:
    fake = FakeOrrery(leases=[[job()]], chat=chat_ok)
    worker = Worker(SETTINGS, default_registry(), transport=fake.transport(), sleep=quick)
    await run_until(worker, lambda: fake.reports())
    [(report, body)] = fake.reports()
    assert report == "complete"
    assert body["attempt"] == 1
    assert body["result"]["ok"] is True
    assert body["result"]["model"] == "fake/model"
    # The LLM call went to the proxy with the job's key.
    proxied = [call for call in fake.calls if call[0].endswith("/chat/completions")]
    assert proxied[0][1] == f"Bearer {JOB_KEY}"
    assert proxied[0][2]["max_tokens"] == 4


@pytest.mark.parametrize(
    ("raised", "retryable", "error"),
    [
        (RetryableError("provider 429", 7), True, "provider 429"),
        (FatalError("refused"), False, "refused"),
        (KeyError("secret payload text"), True, "the job's handler failed (KeyError)"),
    ],
)
async def test_failures_are_reported_as_retryable_or_not(
    raised: Exception, retryable: bool, error: str
) -> None:
    async def handler(context: JobContext) -> dict[str, Any]:
        raise raised

    fake = FakeOrrery(leases=[[job()]])
    worker = Worker(SETTINGS, registry(handler), transport=fake.transport(), sleep=quick)
    await run_until(worker, lambda: fake.reports())
    [(report, body)] = fake.reports()
    assert report == "fail"
    assert body["retryable"] is retryable
    assert body["error"] == error
    # An unexpected error's message (payload content) is never reported.
    assert "secret payload" not in str(body)


async def test_a_lost_lease_cancels_the_job() -> None:
    started = asyncio.Event()

    async def handler(context: JobContext) -> dict[str, Any]:
        started.set()
        await asyncio.sleep(3600)
        return {}

    fake = FakeOrrery(leases=[[job()]], heartbeat_status=409)
    worker = Worker(SETTINGS, registry(handler), transport=fake.transport(), sleep=quick)
    await run_until(worker, lambda: any(c[0].endswith("/heartbeat") for c in fake.calls))
    # Abandoned, not reported: the lease belongs to someone else now.
    assert fake.reports() == []
    assert started.is_set()


async def test_shutdown_releases_the_jobs_in_flight() -> None:
    async def handler(context: JobContext) -> dict[str, Any]:
        await asyncio.sleep(3600)
        return {}

    fake = FakeOrrery(leases=[[job("a"), job("b")]])
    worker = Worker(SETTINGS, registry(handler), transport=fake.transport())
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(5):
        while len(worker._running) < 2:
            await asyncio.sleep(0.01)
    stop.set()
    async with asyncio.timeout(5):
        await running
    reports = fake.reports()
    assert len(reports) == 2
    for report, body in reports:
        assert report == "fail"
        assert body["retryable"] is True
        assert body["error"] == SHUTDOWN_ERROR
        assert body["retry_after_seconds"] == 0


async def test_transient_lease_errors_back_off_and_recover(
    caplog: pytest.LogCaptureFixture,
) -> None:
    fake = FakeOrrery(lease_errors=[503, 503], leases=[[job()]], chat=chat_ok)
    worker = Worker(SETTINGS, default_registry(), transport=fake.transport(), sleep=quick)
    worker_logger = logging.getLogger("orrery_worker")
    worker_logger.propagate = True
    with caplog.at_level(logging.DEBUG):
        await run_until(worker, lambda: fake.reports(), timeout=15)
    assert fake.reports()[0][0] == "complete"
    leases = [c for c in fake.calls if c[0].endswith("/lease")]
    assert len(leases) >= 3
    # No log line names a key, a token or the payload.
    for record in caplog.records:
        text = record.getMessage() + str(record.__dict__)
        assert JOB_KEY not in text
        assert TOKEN not in text
        assert "hi" not in record.getMessage()


CANARY = "customer-content-canary@example.invalid"


async def test_customer_content_of_a_job_reaches_no_log_line(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Data model 4.4: at the finest level, neither a payload nor a model output is logged."""

    def chat(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={
                "choices": [{"message": {"content": f"echo {CANARY}"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1},
            },
        )

    fake = FakeOrrery(
        leases=[[job(model="fake/model", max_tokens=4, prompt=CANARY)]],
        chat=chat,
    )
    worker = Worker(SETTINGS, default_registry(), transport=fake.transport(), sleep=quick)
    worker_logger = logging.getLogger("orrery_worker")
    worker_logger.propagate = True
    with caplog.at_level(logging.DEBUG):
        await run_until(worker, lambda: fake.reports(), timeout=15)
    assert fake.reports()[0][0] == "complete"
    for record in caplog.records:
        text = record.getMessage() + str(record.__dict__)
        assert CANARY not in text, text


def test_backoff_doubles_up_to_its_cap_with_jitter() -> None:
    backoff = Backoff(base=1.0, cap=8.0)
    delays = [backoff.next() for _ in range(6)]
    assert 0.5 <= delays[0] <= 1.0
    assert all(delay <= 8.0 for delay in delays)
    assert delays[-1] >= 4.0
    assert backoff.next(at_least=6.0) >= 6.0
    backoff.reset()
    assert backoff.next() <= 1.0


def test_workers_run_only_kinds_they_can_handle() -> None:
    with pytest.raises(ValueError, match="no handler"):
        Worker(
            Settings(url="http://x", token=TOKEN, worker_id="w", kinds=("unknown_future_kind",)),
            default_registry(),
        )
    with pytest.raises(ValueError, match="no job kinds"):
        Worker(Settings(url="http://x", token=TOKEN, worker_id="w"), Registry())


class ClosingTransport(httpx.AsyncBaseTransport):
    """A transport that refuses requests once it is closed."""

    def __init__(self, inner: httpx.AsyncBaseTransport) -> None:
        self.inner = inner
        self.closed = False

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        if self.closed:
            raise httpx.ReadError("the connection pool was closed")
        return await self.inner.handle_async_request(request)

    async def aclose(self) -> None:
        self.closed = True


async def test_a_finished_job_leaves_the_shared_connections_open() -> None:
    fake = FakeOrrery(leases=[[job("a"), job("b")]])
    statuses: list[int] = []

    def reported(job_id: str) -> bool:
        return any(path.endswith(f"/{job_id}/complete") for path, _, _ in fake.calls)

    async def handler(context: JobContext) -> dict[str, Any]:
        if context.job.id == "b":
            # After job a's end, and its API client's close.
            while not reported("a"):
                await asyncio.sleep(0.01)
            await asyncio.sleep(0.05)
            statuses.append((await context.api.get("/runs/x")).status_code)
        return {"ok": True, "model": "m", "latency_ms": 1}

    transport = ClosingTransport(fake.transport())
    worker = Worker(SETTINGS, registry(handler), transport=transport, sleep=quick)
    await run_until(worker, lambda: len(fake.reports()) == 2)
    assert statuses == [404]
    assert [report for report, _ in fake.reports()] == ["complete", "complete"]
    # The worker closes the pool when it stops.
    assert transport.closed


async def test_permanent_completion_rejection_fails_the_job_without_retry() -> None:
    class RejectsCompletion(FakeOrrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            response = super().handle(request)
            if request.url.path.endswith("/complete"):
                return httpx.Response(400, json={"error": {"code": "invalid_request"}})
            return response

    async def handler(context: JobContext) -> dict[str, Any]:
        return {"answer": "ok"}

    fake = RejectsCompletion()
    worker = Worker(SETTINGS, registry(handler), transport=fake.transport(), sleep=quick)
    try:
        await worker._run_job(LeasedJob.from_json(job()))
    finally:
        await worker.http.aclose()
        await worker.client.aclose()
    [(complete, _), (failure, body)] = fake.reports()
    assert complete == "complete"
    assert failure == "fail"
    assert body["retryable"] is False
    assert "completion rejected" in body["error"]
    assert "400" in body["error"]
