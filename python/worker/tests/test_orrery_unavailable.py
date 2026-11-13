"""orrery's own unavailability consumes no attempt (ADR 0039, decision K3).

A job whose calls to orrery get 503 or 429, time out or reach nothing reports
its lease's end as ``orrery_unavailable``, so the server requeues it without
consuming an attempt; such a failure is never the last attempt, so it never
turns into error feedback.
"""

from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from fake_orrery import job
from test_evaluate_run import LLM, Orrery, leased, run
from test_runtime_contract import ScriptedClient, make
from test_runtime_contract import leased as runtime_leased

from orrery_worker.client import WorkerClient
from orrery_worker.job_api import JobApi
from orrery_worker.jobs import LeasedJob, OrreryUnavailableError, RetryableError
from orrery_worker.registry import JobContext

pytestmark = pytest.mark.anyio


async def test_a_job_that_orrery_could_not_answer_is_reported_as_such() -> None:
    async def unanswered(_context: JobContext) -> dict[str, Any]:
        raise OrreryUnavailableError("orrery answered 503 (unavailable) to writing feedback", 2.0)

    client = ScriptedClient()
    worker = make(unanswered, client)
    the_job = runtime_leased()
    await worker._run_job(the_job)
    assert client.report_calls == [
        (
            "fail",
            (
                the_job,
                "orrery answered 503 (unavailable) to writing feedback",
                True,
                2.0,
                "orrery_unavailable",
            ),
        )
    ]


async def test_the_failure_names_its_cause_only_when_orrery_could_not_answer() -> None:
    bodies: list[dict[str, Any]] = []

    def answer(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(200, json=job())

    client = WorkerClient(
        "http://orrery.test/api/v1", "token", "w", transport=httpx.MockTransport(answer)
    )
    the_job = runtime_leased()
    await client.fail(the_job, "provider 500", True)
    await client.fail(the_job, "orrery 503", True, None, "orrery_unavailable")
    await client.aclose()
    assert "cause" not in bodies[0]
    assert bodies[1]["cause"] == "orrery_unavailable"


@pytest.mark.parametrize("status", [429, 503])
async def test_orrerys_own_refusals_and_silence_are_orrery_unavailable(status: int) -> None:
    def refuse(request: httpx.Request) -> httpx.Response:
        return httpx.Response(status, json={"error": {"code": "unavailable"}})

    def silent(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("slow")

    for handler in (refuse, silent):
        api = JobApi(
            httpx.AsyncClient(
                base_url="http://orrery.test/api/v1", transport=httpx.MockTransport(handler)
            ),
            "http://orrery.test",
        )
        with pytest.raises(OrreryUnavailableError):
            await api.feedback({"key": "k"})
    # A 500 is orrery failing, not unavailable: it still consumes the attempt.
    api = JobApi(
        httpx.AsyncClient(
            base_url="http://orrery.test/api/v1",
            transport=httpx.MockTransport(lambda _: httpx.Response(500, json={})),
        ),
        "http://orrery.test",
    )
    with pytest.raises(RetryableError) as raised:
        await api.feedback({"key": "k"})
    assert type(raised.value) is RetryableError


async def test_the_last_attempt_stays_retryable_when_orrery_could_not_answer() -> None:
    orrery = Orrery()
    unanswered = OrreryUnavailableError("the LLM proxy is unreachable (ConnectError)")
    with pytest.raises(OrreryUnavailableError):
        await run(orrery, LLM("", unanswered), leased(attempt=5, max_attempts=5))
    assert orrery.feedback == []


async def test_the_last_attempt_is_the_consumed_ones_not_the_lease_number() -> None:
    orrery = Orrery()
    busy = RetryableError("rate limited", 4.0)
    the_job = leased(attempt=9, max_attempts=5)
    # Four leases of nine ended because orrery could not answer.
    the_job = LeasedJob(**{**the_job.__dict__, "charged_attempts": 5 - 1})
    with pytest.raises(RetryableError):
        await run(orrery, LLM("", busy), the_job)
    assert orrery.feedback == []


def test_a_leased_job_reads_its_consumed_attempts_and_older_servers_fall_back() -> None:
    assert LeasedJob.from_json({**job(), "attempts": 7, "charged_attempts": 2}).consumed == 2
    assert LeasedJob.from_json({**job(), "attempts": 7}).consumed == 7
