"""The lease loop's contract: what it asks the worker API for, the backoff
and retry budget of each failure, the context a handler gets, and the log
line each path leaves."""

from __future__ import annotations

import asyncio
import json
import logging
from collections.abc import Iterator
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY, TOKEN, job

from orrery_worker import runtime
from orrery_worker.client import LeaseLost, TransientError, Unauthorized, WorkerApiError
from orrery_worker.jobs import FatalError, LeasedJob, RetryableError
from orrery_worker.registry import JobContext, Registry
from orrery_worker.runtime import SHUTDOWN_ERROR, Backoff, Worker
from orrery_worker.settings import Settings

pytestmark = pytest.mark.anyio

SETTINGS = Settings(
    url="http://orrery",
    token=TOKEN,
    worker_id="w1",
    concurrency=2,
    lease_seconds=60,
    wait_seconds=7,
    shutdown_grace_seconds=0,
    http_timeout_seconds=17,
    llm_timeout_seconds=170,
)


@pytest.fixture
def records() -> Iterator[list[logging.LogRecord]]:
    kept: list[logging.LogRecord] = []

    class Keep(logging.Handler):
        def emit(self, record: logging.LogRecord) -> None:
            kept.append(record)

    keep = Keep()
    logger = logging.getLogger("orrery_worker")
    previous = logger.level
    logger.addHandler(keep)
    logger.setLevel(logging.INFO)
    yield kept
    logger.removeHandler(keep)
    logger.setLevel(previous)


def line(records: list[logging.LogRecord], message: str) -> logging.LogRecord:
    matching = [record for record in records if record.getMessage() == message]
    assert matching, message
    return matching[0]


def fields(record: logging.LogRecord, *names: str) -> dict[str, Any]:
    return {name: record.__dict__[name] for name in names}


JOB_FIELDS = {"worker_id": "w1", "job_id": "job-1", "kind": "k", "attempt": 1}


def leased(job_id: str = "job-1", attempt: int = 1) -> LeasedJob:
    return LeasedJob.from_json({**job(job_id, kind="k"), "attempts": attempt})


class ScriptedClient:
    """The worker API as a script: each call takes the next entry of its
    list, an exception raises, ``None`` (or the end of the list) succeeds."""

    def __init__(
        self,
        leases: list[Any] | None = None,
        heartbeats: list[Any] | None = None,
        reports: list[Any] | None = None,
    ) -> None:
        self.leases = leases or []
        self.heartbeats = heartbeats or []
        self.reports = reports or []
        self.lease_calls: list[tuple[list[str], int, int, int]] = []
        self.heartbeat_calls: list[tuple[LeasedJob, int]] = []
        self.report_calls: list[tuple[str, tuple[Any, ...]]] = []
        self.closed = False
        self.idle = asyncio.Event()

    async def lease(
        self, kinds: list[str], free: int, wait_seconds: int, lease_seconds: int
    ) -> list[LeasedJob]:
        self.lease_calls.append((kinds, free, wait_seconds, lease_seconds))
        if self.leases:
            entry = self.leases.pop(0)
            if isinstance(entry, Exception):
                raise entry
            return list(entry)
        self.idle.set()
        await asyncio.sleep(3600)
        return []

    async def heartbeat(self, job_: LeasedJob, extend: int) -> None:
        self.heartbeat_calls.append((job_, extend))
        if self.heartbeats:
            entry = self.heartbeats.pop(0)
            if isinstance(entry, Exception):
                raise entry

    def _report(self, kind: str, args: tuple[Any, ...]) -> None:
        self.report_calls.append((kind, args))
        if self.reports:
            entry = self.reports.pop(0)
            if isinstance(entry, Exception):
                raise entry

    async def complete(self, *args: Any) -> None:
        self._report("complete", args)

    async def fail(self, *args: Any) -> None:
        self._report("fail", args)

    async def aclose(self) -> None:
        self.closed = True


async def no_sleep(_seconds: float) -> None:
    await asyncio.sleep(0)


def make(
    handler: Any,
    client: ScriptedClient,
    settings: Settings = SETTINGS,
    sleep: Any = no_sleep,
) -> Worker:
    registry = Registry()
    registry.register("k", handler)
    return Worker(
        settings,
        registry,
        client=client,  # type: ignore[arg-type]
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json={})),
        sleep=sleep,
    )


async def run_until(worker: Worker, done: Any, stop: asyncio.Event | None = None) -> None:
    stop = stop or asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    try:
        async with asyncio.timeout(5):
            while not done():
                await asyncio.sleep(0.005)
    finally:
        stop.set()
    async with asyncio.timeout(5):
        await running


async def done_handler(_context: JobContext) -> dict[str, Any]:
    return {"ok": True}


# --- Backoff -------------------------------------------------------------


def test_backoff_doubles_from_its_base_to_its_cap_at_the_top_of_the_jitter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bounds: list[tuple[float, float]] = []

    def top(low: float, high: float) -> float:
        bounds.append((low, high))
        return high

    monkeypatch.setattr(runtime.random, "uniform", top)
    backoff = Backoff(base=2.0, cap=9.0)
    assert [backoff.next() for _ in range(4)] == [2.0, 4.0, 8.0, 9.0]
    assert bounds == [(1.0, 2.0), (2.0, 4.0), (4.0, 8.0), (4.5, 9.0)]
    assert backoff.failures == 4


def test_a_servers_delay_is_honored_up_to_the_cap(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(runtime.random, "uniform", lambda low, _high: low)
    backoff = Backoff(base=1.0, cap=10.0)
    assert backoff.next(at_least=5.0) == 5.0
    assert backoff.next(at_least=100.0) == 10.0
    assert backoff.next(at_least=0.0) == 2.0
    assert backoff.next(at_least=None) == 4.0


def test_backoff_starts_over_after_a_reset() -> None:
    backoff = Backoff(base=1.0, cap=16.0)
    backoff.failures = 5
    backoff.reset()
    assert backoff.failures == 0


def test_the_default_backoff_is_one_second_to_thirty(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(runtime.random, "uniform", lambda _low, high: high)
    backoff = Backoff()
    assert backoff.next() == 1.0
    assert backoff.failures == 1
    backoff.failures = 20
    assert backoff.next() == 30.0


# --- Construction --------------------------------------------------------


def test_the_worker_builds_its_clients_from_the_settings() -> None:
    transport = httpx.MockTransport(lambda _: httpx.Response(200))
    settings = Settings(
        url="http://o",
        token=TOKEN,
        worker_id="w9",
        http_timeout_seconds=17,
        llm_timeout_seconds=170,
    )
    registry = Registry()
    registry.register("k", done_handler)
    worker = Worker(settings, registry, transport=transport)
    assert worker.client._http.base_url == httpx.URL("http://o/api/v1/worker/jobs/")
    assert worker.http.timeout == httpx.Timeout(170)
    assert worker._transport is transport
    assert worker.settings is settings
    assert worker.registry is registry
    assert worker._running == {}


async def test_the_workers_own_client_leases_with_its_token_id_and_timeout() -> None:
    requests: list[httpx.Request] = []

    def answer(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        return httpx.Response(200, json={"jobs": []})

    settings = Settings(
        url="http://o", token=TOKEN, worker_id="w9", http_timeout_seconds=17, kinds=("k",)
    )
    registry = Registry()
    registry.register("k", done_handler)
    worker = Worker(settings, registry, transport=httpx.MockTransport(answer))
    await worker.client.lease(["k"], 1, 3, 60)
    await worker.client.aclose()
    assert len(requests) == 1
    assert requests[0].headers["authorization"] == f"Bearer {TOKEN}"
    assert json.loads(requests[0].content)["worker_id"] == "w9"
    assert requests[0].extensions["timeout"]["read"] == 20


def test_a_given_client_and_a_default_transport_are_used() -> None:
    client = ScriptedClient()
    registry = Registry()
    registry.register("k", done_handler)
    worker = Worker(SETTINGS, registry, client=client)  # type: ignore[arg-type]
    assert worker.client is client
    assert isinstance(worker._transport, httpx.AsyncHTTPTransport)


def test_kinds_default_to_the_registry_and_can_be_narrowed() -> None:
    registry = Registry()
    registry.register("b", done_handler)
    registry.register("a", done_handler)
    client: Any = ScriptedClient()
    assert Worker(SETTINGS, registry, client=client).kinds == ["a", "b"]
    narrowed = Settings(url="http://x", token=TOKEN, worker_id="w", kinds=("b",))
    assert Worker(narrowed, registry, client=client).kinds == ["b"]


def test_unknown_kinds_are_named_and_no_kinds_at_all_is_refused() -> None:
    registry = Registry()
    registry.register("a", done_handler)
    client: Any = ScriptedClient()
    unknown = Settings(url="http://x", token=TOKEN, worker_id="w", kinds=("a", "x", "y"))
    with pytest.raises(ValueError, match=r"^no handler for the kinds x, y$"):
        Worker(unknown, registry, client=client)
    with pytest.raises(ValueError, match=r"^the worker has no job kinds to run$"):
        Worker(SETTINGS, Registry(), client=client)


# --- The lease loop ------------------------------------------------------


async def test_a_run_says_it_started_and_stopped_and_closes_its_clients(
    records: list[logging.LogRecord],
) -> None:
    client = ScriptedClient()
    registry = Registry()
    registry.register("k", done_handler)
    registry.register("a", done_handler)
    worker = Worker(
        SETTINGS,
        registry,
        client=client,  # type: ignore[arg-type]
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json={})),
        sleep=no_sleep,
    )
    await run_until(worker, lambda: client.idle.is_set())
    assert fields(line(records, "worker started"), "worker_id", "jobs") == {
        "worker_id": "w1",
        "jobs": "a,k",
    }
    assert line(records, "worker stopped").levelno == logging.INFO
    assert fields(line(records, "worker stopped"), "worker_id") == {"worker_id": "w1"}
    assert client.closed
    assert worker.http.is_closed


async def test_a_run_leases_its_free_slots_with_its_settings() -> None:
    client = ScriptedClient(leases=[[]])
    settings = Settings(
        url="http://o",
        token=TOKEN,
        worker_id="w",
        concurrency=3,
        wait_seconds=11,
        lease_seconds=44,
    )
    worker = make(done_handler, client, settings)
    await run_until(worker, lambda: len(client.lease_calls) >= 2)
    assert client.lease_calls[0] == (["k"], 3, 11, 44)
    assert client.lease_calls[1] == (["k"], 3, 11, 44)


async def test_a_run_leases_only_what_is_free_and_waits_when_full() -> None:
    release = asyncio.Event()

    async def wait_for_release(_context: JobContext) -> dict[str, Any]:
        await release.wait()
        return {}

    client = ScriptedClient(leases=[[leased("a")], [leased("b")], [leased("c")]])
    settings = Settings(url="http://o", token=TOKEN, worker_id="w", concurrency=2, wait_seconds=0)
    worker = make(wait_for_release, client, settings)
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(5):
        while len(worker._running) < 2:
            await asyncio.sleep(0.005)
        # Both slots are full: no lease is asked for, not even of zero jobs.
        await asyncio.sleep(0.05)
        assert [call[1] for call in client.lease_calls] == [2, 1]
        release.set()
        # The jobs end, the slots are free again and the loop leases.
        while len(client.lease_calls) < 3:
            await asyncio.sleep(0.005)
    assert client.lease_calls[2][1] == 2
    stop.set()
    async with asyncio.timeout(5):
        await running


async def test_a_finished_job_frees_its_slot() -> None:
    client = ScriptedClient(leases=[[leased()]])
    worker = make(done_handler, client)
    await run_until(worker, lambda: client.report_calls and not worker._running)
    assert worker._running == {}


async def test_stopping_during_a_long_poll_cancels_it() -> None:
    client = ScriptedClient()
    worker = make(done_handler, client)
    await run_until(worker, lambda: client.idle.is_set())
    assert client.report_calls == []


async def test_a_lease_error_backs_off_and_stops_early(
    monkeypatch: pytest.MonkeyPatch, records: list[logging.LogRecord]
) -> None:
    client = ScriptedClient(leases=[TransientError("busy", 7.0), Unauthorized("revoked")])
    worker = make(done_handler, client)
    pauses: list[float] = []

    async def pause(_stop: asyncio.Event, seconds: float) -> None:
        pauses.append(seconds)

    monkeypatch.setattr(worker, "_pause", pause)
    monkeypatch.setattr(runtime.random, "uniform", lambda _low, high: high)
    await run_until(worker, lambda: client.idle.is_set())
    # Retry-After is honored; then the doubled delay.
    assert pauses == [7.0, 2.0]
    transient, unauthorized = [
        record for record in records if record.getMessage() == "leasing failed; retrying"
    ]
    assert transient.levelno == logging.WARNING
    assert fields(transient, "error", "retry_in_s") == {"error": "busy", "retry_in_s": 7.0}
    assert unauthorized.levelno == logging.ERROR
    assert fields(unauthorized, "error", "retry_in_s") == {"error": "revoked", "retry_in_s": 2.0}


async def test_a_successful_lease_resets_the_backoff(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    client = ScriptedClient(leases=[TransientError("a"), [], TransientError("b")])
    worker = make(done_handler, client)
    pauses: list[float] = []

    async def pause(_stop: asyncio.Event, seconds: float) -> None:
        pauses.append(seconds)

    monkeypatch.setattr(worker, "_pause", pause)
    monkeypatch.setattr(runtime.random, "uniform", lambda _low, high: high)
    await run_until(worker, lambda: client.idle.is_set())
    assert pauses == [1.0, 1.0]


async def test_a_lease_that_fails_as_it_stops_ends_the_run_quietly() -> None:
    """A long poll that errors at the moment the worker stops."""

    class Failing(ScriptedClient):
        def __init__(self) -> None:
            super().__init__()
            self.stop = asyncio.Event()

        async def lease(
            self, kinds: list[str], free: int, wait_seconds: int, lease_seconds: int
        ) -> list[LeasedJob]:
            self.stop.set()
            await asyncio.sleep(0)
            raise TransientError("busy as it stopped")

    client = Failing()
    worker = make(done_handler, client)
    async with asyncio.timeout(5):
        await worker.run(client.stop)
    assert client.closed


async def test_the_logged_retry_delay_is_rounded_to_hundredths(
    monkeypatch: pytest.MonkeyPatch, records: list[logging.LogRecord]
) -> None:
    client = ScriptedClient(leases=[TransientError("busy")])
    worker = make(done_handler, client)

    async def pause(_stop: asyncio.Event, _seconds: float) -> None:
        return None

    monkeypatch.setattr(worker, "_pause", pause)
    monkeypatch.setattr(runtime.random, "uniform", lambda _low, _high: 0.123456)
    await run_until(worker, lambda: client.idle.is_set())
    assert fields(line(records, "leasing failed; retrying"), "retry_in_s") == {"retry_in_s": 0.12}


async def test_a_pause_ends_when_stopped() -> None:
    worker = make(done_handler, ScriptedClient())
    stop = asyncio.Event()
    stop.set()
    async with asyncio.timeout(1):
        await worker._pause(stop, 3600)


async def test_a_pause_lasts_its_duration_when_not_stopped() -> None:
    worker = make(done_handler, ScriptedClient())
    async with asyncio.timeout(1):
        await worker._pause(asyncio.Event(), 0.001)


# --- Draining ------------------------------------------------------------


async def test_an_idle_drain_has_nothing_to_say(records: list[logging.LogRecord]) -> None:
    worker = make(done_handler, ScriptedClient())
    await worker._drain()
    assert worker._stopping is True
    assert not any(r.getMessage() == "waiting for jobs in flight" for r in records)


async def test_jobs_finishing_within_the_grace_are_not_released(
    records: list[logging.LogRecord],
) -> None:
    release = asyncio.Event()

    async def wait_then_finish(_context: JobContext) -> dict[str, Any]:
        await release.wait()
        return {"ok": True}

    client = ScriptedClient(leases=[[leased()]])
    settings = Settings(
        url="http://o", token=TOKEN, worker_id="w1", concurrency=2, shutdown_grace_seconds=30
    )
    worker = make(wait_then_finish, client, settings)
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(5):
        while not worker._running:
            await asyncio.sleep(0.005)
    stop.set()
    await asyncio.sleep(0.05)
    assert fields(line(records, "waiting for jobs in flight"), "in_flight", "worker_id") == {
        "in_flight": 1,
        "worker_id": "w1",
    }
    assert not running.done()
    release.set()
    async with asyncio.timeout(5):
        await running
    assert [report[0] for report in client.report_calls] == ["complete"]


async def test_jobs_past_the_grace_are_released_as_retryable_with_no_delay(
    records: list[logging.LogRecord],
) -> None:
    async def sleep_forever(_context: JobContext) -> dict[str, Any]:
        await asyncio.sleep(3600)
        return {}

    client = ScriptedClient(leases=[[leased()]])
    worker = make(sleep_forever, client)
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(5):
        while not worker._running:
            await asyncio.sleep(0.005)
    stop.set()
    async with asyncio.timeout(5):
        await running
    [(report, arguments)] = client.report_calls
    assert report == "fail"
    assert arguments == (leased(), SHUTDOWN_ERROR, True, 0)
    release = line(records, "releasing job: the worker is shutting down")
    assert fields(release, *JOB_FIELDS) == JOB_FIELDS


# --- One job -------------------------------------------------------------


async def test_a_handler_gets_a_context_made_for_its_job() -> None:
    seen: list[JobContext] = []

    async def capture(context: JobContext) -> dict[str, Any]:
        seen.append(context)
        return {}

    client = ScriptedClient()
    worker = make(capture, client)
    the_job = leased()
    await worker._run_job(the_job)
    [context] = seen
    assert context.job is the_job
    assert context.url == "http://orrery"
    assert context.api.base_url == httpx.URL("http://orrery/api/v1/")
    assert context.api.headers["x-api-key"] == JOB_KEY
    assert context.api.timeout == httpx.Timeout(17)
    assert context.llm._url == "http://orrery/api/v1/worker/llm/chat/completions"  # type: ignore[attr-defined]
    assert context.llm._http is worker.http  # type: ignore[attr-defined]
    # The job's API client is closed with the job, the shared pool is not.
    assert context.api.is_closed
    assert not worker.http.is_closed


async def test_a_job_without_a_handler_is_failed_for_good() -> None:
    client = ScriptedClient()
    worker = make(done_handler, client)
    the_job = LeasedJob.from_json({**job("j", kind="unknown"), "attempts": 1})
    await worker._run_job(the_job)
    assert client.report_calls == [("fail", (the_job, "no handler for unknown", False))]


async def test_a_success_is_completed_with_the_handlers_result(
    records: list[logging.LogRecord],
) -> None:
    client = ScriptedClient()
    worker = make(done_handler, client)
    the_job = leased()
    await worker._run_job(the_job)
    assert client.report_calls == [("complete", (the_job, {"ok": True}))]
    assert line(records, "job started").levelno == logging.INFO
    assert fields(line(records, "job started"), *JOB_FIELDS) == JOB_FIELDS
    assert line(records, "job succeeded").levelno == logging.INFO
    assert fields(line(records, "job succeeded"), *JOB_FIELDS) == JOB_FIELDS


async def test_a_job_error_is_reported_with_its_retry_delay(
    records: list[logging.LogRecord],
) -> None:
    async def busy(_context: JobContext) -> dict[str, Any]:
        raise RetryableError("provider 429", 7.0)

    client = ScriptedClient()
    worker = make(busy, client)
    the_job = leased()
    await worker._run_job(the_job)
    assert client.report_calls == [("fail", (the_job, "provider 429", True, 7.0))]
    failed = line(records, "job failed")
    assert failed.levelno == logging.INFO
    assert fields(failed, *JOB_FIELDS, "retryable", "error") == {
        **JOB_FIELDS,
        "retryable": True,
        "error": "provider 429",
    }


async def test_a_fatal_error_has_no_delay() -> None:
    async def refused(_context: JobContext) -> dict[str, Any]:
        raise FatalError("no")

    client = ScriptedClient()
    worker = make(refused, client)
    the_job = leased()
    await worker._run_job(the_job)
    assert client.report_calls == [("fail", (the_job, "no", False, None))]


async def test_an_unexpected_exception_is_reported_as_a_retryable_type_name(
    records: list[logging.LogRecord],
) -> None:
    async def crash(_context: JobContext) -> dict[str, Any]:
        raise KeyError("secret")

    client = ScriptedClient()
    worker = make(crash, client)
    the_job = leased()
    await worker._run_job(the_job)
    assert client.report_calls == [("fail", (the_job, "the job's handler failed (KeyError)", True))]
    failed = line(records, "job failed unexpectedly")
    assert failed.levelno == logging.ERROR
    assert failed.exc_info is not None
    assert fields(failed, *JOB_FIELDS, "retryable") == {**JOB_FIELDS, "retryable": True}


async def test_a_rejected_completion_becomes_a_clear_terminal_failure(
    records: list[logging.LogRecord],
) -> None:
    rejection = WorkerApiError("the worker API answered 400 (invalid)")
    client = ScriptedClient(reports=[rejection])
    worker = make(done_handler, client)
    the_job = leased()
    await worker._run_job(the_job)
    expected = "job completion rejected: the worker API answered 400 (invalid)"
    assert client.report_calls == [
        ("complete", (the_job, {"ok": True})),
        ("fail", (the_job, expected, False)),
    ]
    failed = line(records, "job failed")
    assert fields(failed, *JOB_FIELDS, "retryable", "error") == {
        **JOB_FIELDS,
        "retryable": False,
        "error": expected,
    }
    assert not any(r.getMessage() == "job succeeded" for r in records)


async def test_a_job_abandoned_by_its_heartbeat_is_not_reported(
    records: list[logging.LogRecord],
) -> None:
    async def sleep_forever(_context: JobContext) -> dict[str, Any]:
        await asyncio.sleep(3600)
        return {}

    client = ScriptedClient(heartbeats=[LeaseLost("gone")])
    worker = make(sleep_forever, client)
    the_job = leased()
    async with asyncio.timeout(5):
        await worker._run_job(the_job)
    assert client.report_calls == []
    abandoned = line(records, "job abandoned: its lease ended")
    assert abandoned.levelno == logging.WARNING
    assert fields(abandoned, *JOB_FIELDS) == JOB_FIELDS


async def test_the_heartbeat_stops_when_the_job_ends() -> None:
    gate = asyncio.Event()
    sleeps: list[float] = []

    async def counted_sleep(seconds: float) -> None:
        sleeps.append(seconds)
        await gate.wait()

    client = ScriptedClient()
    worker = make(done_handler, client, sleep=counted_sleep)
    await worker._run_job(leased())
    gate.set()
    await asyncio.sleep(0.01)
    assert client.heartbeat_calls == []


# --- The heartbeat ------------------------------------------------------


async def test_a_heartbeat_extends_the_lease_every_third_of_it(
    records: list[logging.LogRecord],
) -> None:
    sleeps: list[float] = []

    async def counted_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    client = ScriptedClient(
        heartbeats=[TransientError("slow"), Unauthorized("no"), None, LeaseLost("gone")]
    )
    settings = Settings(url="http://o", token=TOKEN, worker_id="w1", lease_seconds=90)
    worker = make(done_handler, client, settings, sleep=counted_sleep)
    work: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
    the_job = leased()
    await asyncio.wait_for(worker._heartbeat(the_job, work), timeout=5)
    assert sleeps == [30.0, 30.0, 30.0, 30.0]
    assert client.heartbeat_calls == [(the_job, 90)] * 4
    assert work.cancelled()
    failures = [r for r in records if r.getMessage() == "a heartbeat failed; trying again"]
    assert [r.levelno for r in failures] == [logging.WARNING, logging.WARNING]
    assert fields(failures[0], *JOB_FIELDS, "error") == {**JOB_FIELDS, "error": "slow"}
    assert fields(failures[1], *JOB_FIELDS, "error") == {**JOB_FIELDS, "error": "no"}


async def test_a_very_short_lease_heartbeats_at_most_once_a_second() -> None:
    sleeps: list[float] = []

    async def counted_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    client = ScriptedClient(heartbeats=[LeaseLost("gone")])
    settings = Settings(url="http://o", token=TOKEN, worker_id="w1", lease_seconds=2)
    worker = make(done_handler, client, settings, sleep=counted_sleep)
    work: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
    await asyncio.wait_for(worker._heartbeat(leased(), work), timeout=5)
    assert sleeps == [1.0]


# --- Reporting a job's end --------------------------------------------


async def test_the_logged_report_delay_is_rounded_to_hundredths(
    monkeypatch: pytest.MonkeyPatch, records: list[logging.LogRecord]
) -> None:
    monkeypatch.setattr(runtime.random, "uniform", lambda _low, _high: 0.123456)
    worker = make(done_handler, ScriptedClient())
    errors = [TransientError("busy")]

    async def fail_once() -> None:
        if errors:
            raise errors.pop()

    await worker._report(leased(), fail_once)
    retry = line(records, "reporting a job's end failed; retrying")
    assert fields(retry, "retry_in_s") == {"retry_in_s": 0.12}


async def test_a_report_is_tried_six_times_then_given_up(
    monkeypatch: pytest.MonkeyPatch, records: list[logging.LogRecord]
) -> None:
    sleeps: list[float] = []

    async def counted_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    monkeypatch.setattr(runtime.random, "uniform", lambda _low, high: high)
    worker = make(done_handler, ScriptedClient(), sleep=counted_sleep)
    calls: list[int] = []

    async def always_transient(number: int) -> None:
        calls.append(number)
        raise TransientError("busy")

    await worker._report(leased(), always_transient, 7)
    assert calls == [7] * 6
    assert sleeps == [0.5, 1.0, 2.0, 4.0, 8.0, 10.0]
    retries = [r for r in records if r.getMessage() == "reporting a job's end failed; retrying"]
    assert [r.levelno for r in retries] == [logging.WARNING] * 6
    assert fields(retries[1], *JOB_FIELDS, "error", "retry_in_s") == {
        **JOB_FIELDS,
        "error": "busy",
        "retry_in_s": 1.0,
    }
    gave_up = line(records, "the job's end could not be reported")
    assert gave_up.levelno == logging.ERROR
    assert fields(gave_up, *JOB_FIELDS) == JOB_FIELDS


async def test_a_servers_delay_is_honored_while_reporting(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sleeps: list[float] = []

    async def counted_sleep(seconds: float) -> None:
        sleeps.append(seconds)

    monkeypatch.setattr(runtime.random, "uniform", lambda low, _high: low)
    worker = make(done_handler, ScriptedClient(), sleep=counted_sleep)
    errors = [TransientError("a", 3.0), Unauthorized("b")]

    async def fail_twice() -> None:
        if errors:
            raise errors.pop(0)

    await worker._report(leased(), fail_twice)
    # Retry-After, then an Unauthorized (which has none) at the jitter's bottom.
    assert sleeps == [3.0, 0.5]


async def test_a_lost_lease_ends_the_report(records: list[logging.LogRecord]) -> None:
    worker = make(done_handler, ScriptedClient())
    calls: list[int] = []

    async def lost() -> None:
        calls.append(1)
        raise LeaseLost("gone")

    await worker._report(leased(), lost)
    assert calls == [1]
    warned = line(records, "the job's lease ended before its end was reported")
    assert warned.levelno == logging.WARNING
    assert fields(warned, *JOB_FIELDS) == JOB_FIELDS
    assert not any(r.getMessage() == "the job's end could not be reported" for r in records)


@pytest.mark.parametrize(
    ("handler_kind", "script"),
    [
        ("done", [LeaseLost("gone")]),
        ("fatal", [LeaseLost("gone")]),
        ("crash", [LeaseLost("gone")]),
        ("done", [WorkerApiError("400"), LeaseLost("gone")]),
    ],
    ids=["completion", "job-error", "crash", "rejected-completion"],
)
async def test_a_lost_lease_while_reporting_names_the_job(
    records: list[logging.LogRecord], handler_kind: str, script: list[Exception]
) -> None:
    async def handler(_context: JobContext) -> dict[str, Any]:
        if handler_kind == "fatal":
            raise FatalError("no")
        if handler_kind == "crash":
            raise KeyError("x")
        return {"ok": True}

    client = ScriptedClient(reports=list(script))
    worker = make(handler, client)
    await worker._run_job(leased())
    warned = line(records, "the job's lease ended before its end was reported")
    assert fields(warned, *JOB_FIELDS) == JOB_FIELDS


async def test_a_lost_lease_while_failing_an_unknown_kind_names_the_job(
    records: list[logging.LogRecord],
) -> None:
    client = ScriptedClient(reports=[LeaseLost("gone")])
    worker = make(done_handler, client)
    await worker._run_job(LeasedJob.from_json({**job("j", kind="unknown"), "attempts": 1}))
    warned = line(records, "the job's lease ended before its end was reported")
    assert fields(warned, "job_id", "kind") == {"job_id": "j", "kind": "unknown"}


async def test_a_lost_lease_while_releasing_on_shutdown_names_the_job(
    records: list[logging.LogRecord],
) -> None:
    async def sleep_forever(_context: JobContext) -> dict[str, Any]:
        await asyncio.sleep(3600)
        return {}

    client = ScriptedClient(leases=[[leased()]], reports=[LeaseLost("gone")])
    worker = make(sleep_forever, client)
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    async with asyncio.timeout(5):
        while not worker._running:
            await asyncio.sleep(0.005)
    stop.set()
    async with asyncio.timeout(5):
        await running
    warned = line(records, "the job's lease ended before its end was reported")
    assert fields(warned, *JOB_FIELDS) == JOB_FIELDS


async def test_a_report_that_works_stops_retrying() -> None:
    worker = make(done_handler, ScriptedClient())
    calls: list[int] = []

    async def works() -> None:
        calls.append(1)

    await worker._report(leased(), works)
    assert calls == [1]


async def test_a_permanent_report_error_is_not_swallowed() -> None:
    worker = make(done_handler, ScriptedClient())

    async def rejected() -> None:
        raise WorkerApiError("400")

    with pytest.raises(WorkerApiError):
        await worker._report(leased(), rejected)
