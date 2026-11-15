"""Required evaluator persistence, with the primary job charge kept separate."""

from __future__ import annotations

import importlib
import json
from asyncio import CancelledError
from typing import Any

import httpx
import pytest
from test_evaluate_reconciliation import RejectingFeedbackOrrery
from test_evaluate_run import JUDGE, LLM, RUN, Orrery, leased, run

from orrery_worker.jobs import (
    FatalError,
    JobError,
    OrreryUnavailableError,
    PersistenceError,
    RetryableError,
)
from orrery_worker.llm import LeaseEndedError

pytestmark = pytest.mark.anyio


@pytest.fixture
def persistence_delays(monkeypatch: pytest.MonkeyPatch) -> list[float]:
    delays: list[float] = []

    async def sleep(delay: float) -> None:
        delays.append(delay)

    module = importlib.import_module("orrery_worker.kinds.evaluate_run")
    monkeypatch.setattr(module, "sleep", sleep, raising=False)
    return delays


class CountingLLM(LLM):
    def __init__(self, content: str, error: Exception | None = None) -> None:
        super().__init__(content, error)
        self.calls = 0

    async def chat(self, messages: list[dict[str, Any]], **kwargs: Any) -> Any:
        self.calls += 1
        return await super().chat(messages, **kwargs)


@pytest.mark.parametrize("outage", ["evaluator-error", "rejected-partial-success"])
async def test_error_feedback_recovers_without_reexecuting_the_evaluator(
    outage: str, persistence_delays: list[float]
) -> None:
    """AC:WRK-017 / QUE-014: reconcile every key before the terminal outcome."""

    class Recovering(RejectingFeedbackOrrery):
        def __init__(self) -> None:
            super().__init__()
            self.error_requests: list[dict[str, Any]] = []
            self.failed_body: dict[str, Any] | None = None
            if outage == "evaluator-error":
                self.evaluator = {**JUDGE, "feedback_keys": ["correct", "other"]}

        def handle(self, request: httpx.Request) -> httpx.Response:
            if (
                outage == "evaluator-error"
                and request.url.path == f"/api/v1/runs/{RUN}/payloads/outputs"
            ):
                return httpx.Response(200, json={"a": "4"})
            if request.url.path == "/api/v1/feedback":
                body = json.loads(request.content)
                if body["extra"].get("error"):
                    self.error_requests.append(body)
                    if self.failed_body is None:
                        self.failed_body = body
                        return httpx.Response(503, headers={"retry-after": "2"}, json={})
            return super().handle(request)

    orrery = Recovering()
    llm = CountingLLM("invalid judge JSON")
    with pytest.raises(FatalError, match="evaluator error"):
        await run(orrery, llm, leased())
    expected = set(orrery.evaluator["feedback_keys"])
    assert set(orrery.live) == expected
    for body in orrery.live.values():
        assert body["extra"]["error"] is True
        assert body.get("score") is None
        assert body.get("value") is None
    assert orrery.error_requests[0] == orrery.error_requests[1]
    assert persistence_delays == [2.0]
    assert llm.calls == (1 if outage == "evaluator-error" else 0)
    [batch] = orrery.batches
    assert batch["patch"][0]["outputs"]["outcome"] == "error"
    assert {entry["key"] for entry in batch["patch"][0]["outputs"]["results"]} == expected


async def test_permanent_error_feedback_outage_is_explicit_and_still_charged(
    persistence_delays: list[float],
) -> None:
    """AC:WRK-017 / QUE-014: an unavailable write cannot hide reconciliation loss."""
    orrery = Orrery(feedback_status=503)
    llm = CountingLLM("invalid judge JSON")
    with pytest.raises(JobError) as raised:
        await run(orrery, llm, leased())
    failure = raised.value
    assert isinstance(failure, PersistenceError)
    assert failure.retryable is False
    assert failure.cause == "job"
    assert isinstance(failure.primary, FatalError)
    assert "feedback" in str(failure)
    assert "OrreryUnavailableError" in str(failure)
    assert len(orrery.feedback) == 3
    assert orrery.feedback[0] == orrery.feedback[1] == orrery.feedback[2]
    assert persistence_delays == [0.5, 1.0]
    assert llm.calls == 1
    [batch] = orrery.batches
    assert "feedback" in batch["post"][-1]["error"]
    assert "OrreryUnavailableError" in batch["post"][-1]["error"]


@pytest.mark.parametrize("trace_status", [202, 503, 401])
async def test_invalid_dry_run_preview_requires_its_trace(
    trace_status: int, persistence_delays: list[float]
) -> None:
    """AC:WRK-017: invalid previews need the same trace persistence as valid ones."""

    class Preview(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/langsmith/runs/batch":
                self.batches.append(json.loads(request.content))
                return httpx.Response(trace_status, json={})
            return super().handle(request)

    orrery = Preview()
    llm = CountingLLM("invalid judge JSON")
    if trace_status == 202:
        result = await run(orrery, llm, leased(dry_run=True))
        assert result["feedback_ids"] == []
        assert result["feedback"][0]["is_error"] is True
    else:
        expected = LeaseEndedError if trace_status == 401 else OrreryUnavailableError
        with pytest.raises(expected):
            await run(orrery, llm, leased(dry_run=True))
    assert llm.calls == 1
    assert orrery.feedback == []
    assert len(orrery.batches) == 1
    assert persistence_delays == []


@pytest.mark.parametrize("recover", [True, False])
async def test_failed_provider_trace_retries_the_same_batch_without_another_call(
    recover: bool, persistence_delays: list[float]
) -> None:
    """AC:QUE-014 / WRK-017: retry persistence while retaining provider charging."""

    class Tracing(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/langsmith/runs/batch":
                self.batches.append(json.loads(request.content))
                status = 202 if recover and len(self.batches) > 1 else 503
                return httpx.Response(status, json={})
            return super().handle(request)

    primary = RetryableError("provider failed", 4.0)
    orrery = Tracing()
    llm = CountingLLM("", primary)
    with pytest.raises(JobError) as raised:
        await run(orrery, llm, leased())
    failure = raised.value
    if recover:
        assert failure is primary
    else:
        assert isinstance(failure, PersistenceError)
        assert failure.primary is primary
        assert "trace" in str(failure)
        assert "OrreryUnavailableError" in str(failure)
    assert failure.retryable is True
    assert failure.retry_after == 4.0
    assert failure.cause == "job"
    assert len(orrery.batches) == (2 if recover else 3)
    assert all(batch == orrery.batches[0] for batch in orrery.batches)
    assert persistence_delays == ([0.5] if recover else [0.5, 1.0])
    assert orrery.feedback == []
    assert llm.calls == 1


@pytest.mark.parametrize(
    "primary",
    [
        FatalError("invalid judge"),
        RetryableError("provider failed", 4),
        OrreryUnavailableError("proxy unreachable", 2),
    ],
    ids=["fatal-provider", "retryable-provider", "orrery-unavailable"],
)
async def test_runtime_reports_the_primary_charge_when_persistence_failed(
    primary: JobError,
) -> None:
    """AC:QUE-014: reporting incomplete persistence must retain the charge cause."""
    from test_runtime_contract import ScriptedClient, make
    from test_runtime_contract import leased as runtime_leased

    from orrery_worker.registry import JobContext

    failure = PersistenceError.for_primary(
        primary, "evaluator trace", OrreryUnavailableError("orrery 503")
    )

    async def handler(_context: JobContext) -> dict[str, Any]:
        raise failure

    client = ScriptedClient()
    worker = make(handler, client)
    job = runtime_leased()
    await worker._run_job(job)
    arguments: tuple[Any, ...] = (job, str(failure), primary.retryable, primary.retry_after)
    if primary.cause != "job":
        arguments += (primary.cause,)
    assert client.report_calls == [("fail", arguments)]


async def test_ended_feedback_lease_does_not_retry_persistence(
    persistence_delays: list[float],
) -> None:
    """AC:WRK-017: preserve lease fencing even when tracing is unavailable too."""

    class Ended(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/langsmith/runs/batch":
                self.batches.append(json.loads(request.content))
                return httpx.Response(503, json={})
            return super().handle(request)

    orrery = Ended(feedback_status=401)
    llm = CountingLLM('{"reasoning":"right","correct":true}')
    with pytest.raises(LeaseEndedError):
        await run(orrery, llm, leased())
    assert len(orrery.feedback) == 1
    assert len(orrery.batches) == 1
    assert persistence_delays == []
    assert llm.calls == 1


async def test_cancellation_during_feedback_retry_stops_persistence(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """AC:WRK-017: heartbeat cancellation stops writes within the same lease."""
    delays: list[float] = []

    async def cancel(delay: float) -> None:
        delays.append(delay)
        raise CancelledError

    monkeypatch.setattr(
        importlib.import_module("orrery_worker.kinds.evaluate_run"), "sleep", cancel
    )
    orrery = Orrery(feedback_status=503)
    llm = CountingLLM("invalid judge JSON")
    with pytest.raises(CancelledError):
        await run(orrery, llm, leased())
    assert delays == [0.5]
    assert len(orrery.feedback) == 1
    assert orrery.batches == []
    assert llm.calls == 1
