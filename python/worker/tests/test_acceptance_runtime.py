"""B-2 positive worker controls and refusal of secret-bearing log extras."""

from __future__ import annotations

import asyncio
import json
import logging
from pathlib import Path
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY, TOKEN, FakeOrrery, job

from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.evaluators.sandbox import run_code
from orrery_worker.llm import ProxyProvider
from orrery_worker.logs import JsonFormatter, TextFormatter
from orrery_worker.registry import JobContext, Registry
from orrery_worker.runtime import Worker
from orrery_worker.settings import Settings

pytestmark = pytest.mark.anyio


async def test_acceptance_worker_runs_only_available_slots_and_heartbeats() -> None:
    entered: set[str] = set()
    active: set[str] = set()
    peak = 0
    release = asyncio.Event()
    fake = FakeOrrery(leases=[[job("a"), job("b")], [job("c")]])

    async def handler(context: JobContext) -> dict[str, Any]:
        nonlocal peak
        entered.add(context.job.id)
        active.add(context.job.id)
        peak = max(peak, len(active))
        await release.wait()
        active.remove(context.job.id)
        return {"observed_job": context.job.id}

    async def short_sleep(seconds: float) -> None:
        await asyncio.sleep(0.001)

    registry = Registry()
    registry.register("credential_check", handler)
    worker = Worker(
        Settings(
            url="http://orrery",
            token=TOKEN,
            worker_id="acceptance",
            concurrency=2,
            lease_seconds=10,
            wait_seconds=0,
            shutdown_grace_seconds=1,
        ),
        registry,
        transport=fake.transport(),
        sleep=short_sleep,
    )
    stop = asyncio.Event()
    running = asyncio.create_task(worker.run(stop))
    try:
        async with asyncio.timeout(5):
            while not any(path.endswith("/heartbeat") for path, _, _ in fake.calls):
                await asyncio.sleep(0.001)
            assert entered == {"a", "b"}
            assert active == {"a", "b"}
            assert peak == 2
            assert fake.reports() == []
            release.set()
            while len(fake.reports()) < 3:
                await asyncio.sleep(0.001)
        assert entered == {"a", "b", "c"}
        assert active == set()
        assert peak == 2
        assert all(kind == "complete" for kind, _ in fake.reports())
        assert {body["result"]["observed_job"] for _, body in fake.reports()} == entered
        assert all(body["attempt"] == 1 for _, body in fake.reports())
    finally:
        release.set()
        stop.set()
        await asyncio.wait_for(running, timeout=5)


@pytest.mark.parametrize(
    "usage",
    [
        {},
        {"prompt_tokens": 0, "completion_tokens": 0},
        {"prompt_tokens": 3, "completion_tokens": 2},
    ],
)
async def test_acceptance_valid_proxy_responses_do_not_raise_job_errors(
    usage: dict[str, int],
) -> None:
    requests: list[httpx.Request] = []

    def respond(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        return httpx.Response(
            200,
            json={
                "model": "fake-model",
                "choices": [{"message": {"role": "assistant", "content": "accepted"}}],
                "usage": usage,
            },
        )

    async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as http:
        provider = ProxyProvider(http, "http://orrery/api/v1/worker/llm", JOB_KEY)
        result = await provider.chat([{"role": "user", "content": "tiny"}], max_tokens=1)
    assert result.content == "accepted"
    assert result.model == "fake-model"
    assert result.usage.prompt_tokens == usage.get("prompt_tokens", 0)
    assert result.usage.completion_tokens == usage.get("completion_tokens", 0)
    assert len(requests) == 1
    assert json.loads(requests[0].content)["max_tokens"] == 1


@pytest.mark.parametrize("formatter", [JsonFormatter(), TextFormatter()], ids=["json", "text"])
def test_acceptance_log_extras_cannot_disclose_payloads_or_credentials(
    formatter: logging.Formatter,
) -> None:
    record = logging.LogRecord("orrery_worker", logging.INFO, "f", 1, "job finished", (), None)
    record.job_id = "job-1"
    record.attempt = 2
    record.status = "succeeded"
    for field in [
        "token",
        "job_key",
        "api_key",
        "authorization",
        "prompt",
        "completion",
        "payload",
    ]:
        setattr(record, field, f"fake-private-{field}-canary")
    text = formatter.format(record)
    assert "job finished" in text
    assert "job-1" in text
    assert "succeeded" in text
    assert "fake-private-" not in text
    if isinstance(formatter, JsonFormatter):
        parsed = json.loads(text)
        assert set(parsed) == {
            "timestamp",
            "level",
            "logger",
            "message",
            "job_id",
            "attempt",
            "status",
        }
        assert parsed["attempt"] == 2


async def test_acceptance_sandbox_completes_valid_jobs_after_a_failed_job() -> None:
    source = """import os

def evaluate(run, example):
    return {"key": "correct", "score": run["outputs"] == example["outputs"], "cwd": os.getcwd()}
"""
    run = {"inputs": {"q": "2+2"}, "outputs": {"answer": 4}}
    example = {"outputs": {"answer": 4}}
    for iteration in range(2):
        result = await run_code(source, run, example, timeout_seconds=1, memory_mb=64)
        assert result["key"] == "correct"
        assert result["score"] is True
        assert not Path(result["cwd"]).exists()
        if iteration == 0:
            with pytest.raises(EvaluatorError) as failed:
                await run_code(
                    "def evaluate(run, example):\n    raise ValueError('fake-private-canary')",
                    run,
                    example,
                    timeout_seconds=1,
                    memory_mb=64,
                )
            assert "ValueError" in failed.value.public
            assert "fake-private-canary" not in failed.value.public
    assert run == {"inputs": {"q": "2+2"}, "outputs": {"answer": 4}}
    assert example == {"outputs": {"answer": 4}}
