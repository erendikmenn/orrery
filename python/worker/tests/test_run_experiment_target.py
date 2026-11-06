"""Target outcomes, pinned example reads and job-key trace identity."""

from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY

from orrery_worker.jobs import FatalError, LeasedJob, RetryableError
from orrery_worker.kinds.run_experiment_target import run_experiment_target
from orrery_worker.llm import ChatResult, ProviderRefusedError, Usage
from orrery_worker.registry import JobContext

pytestmark = pytest.mark.anyio
RUN = "11111111-1111-7111-8111-111111111111"
PROJECT = "22222222-2222-7222-8222-222222222222"
EXAMPLE = "33333333-3333-7333-8333-333333333333"


class Api:
    def __init__(self) -> None:
        self.batches: list[dict[str, Any]] = []

    def handle(self, request: httpx.Request) -> httpx.Response:
        assert request.headers["x-api-key"] == JOB_KEY
        if request.url.path == f"/api/v1/datasets/d/examples/{EXAMPLE}":
            assert request.url.params["version"] == "3"
            return httpx.Response(
                200,
                json={
                    "id": EXAMPLE,
                    "dataset_id": "d",
                    "metadata": {"persona": "terse"},
                    "inputs": {"q": "2+2"},
                    "outputs": {"answer": "4"},
                },
            )
        if request.url.path == "/langsmith/runs/batch":
            self.batches.append(json.loads(request.content))
            return httpx.Response(202, json={})
        return httpx.Response(404, json={"error": {"code": "not_found"}})


class LLM:
    def __init__(self, error: Exception | None = None) -> None:
        self.error = error
        self.calls: list[tuple[list[dict[str, Any]], dict[str, Any]]] = []

    async def chat(self, messages: list[dict[str, Any]], **params: Any) -> ChatResult:
        self.calls.append((messages, params))
        if self.error:
            raise self.error
        return ChatResult("4", "fake", Usage(2, 1), {"choices": [{"message": {"content": "4"}}]})


def job(content: str = "{{inputs.q}}") -> LeasedJob:
    return LeasedJob.from_json(
        {
            "id": "job",
            "workspace_id": "w",
            "kind": "run_experiment_target",
            "attempts": 2,
            "max_attempts": 5,
            "idempotency_key": "item",
            "job_key": JOB_KEY,
            "first_leased_at": "2026-10-29T01:00:00Z",
            "payload": {
                "run_id": RUN,
                "experiment_id": PROJECT,
                "repetition": 2,
                "example": {"dataset_id": "d", "id": EXAMPLE, "version": 3},
                "target_json": json.dumps(
                    {
                        "kind": "chat_completion",
                        "model": "fake",
                        "messages": [{"role": "user", "content": content}],
                        "max_tokens": 8,
                        "top_p": 0.5,
                        "seed": 17,
                        "stop": ["END"],
                    }
                ),
            },
        }
    )


async def execute(api: Api, llm: LLM, content: str = "{{inputs.q}}") -> dict[str, Any]:
    async with httpx.AsyncClient(
        transport=httpx.MockTransport(api.handle),
        headers={"x-api-key": JOB_KEY},
        base_url="http://orrery/api/v1",
    ) as http:
        return await run_experiment_target(JobContext(job(content), llm, http, "http://orrery"))


class NumberApi(Api):
    """Serves an example whose input is a number no float can hold."""

    def __init__(self, number: str) -> None:
        super().__init__()
        self.number = number

    def handle(self, request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith(f"/examples/{EXAMPLE}"):
            body = '{"id":"%s","dataset_id":"d","inputs":{"x":%s}}' % (EXAMPLE, self.number)
            return httpx.Response(200, content=body.encode())
        return super().handle(request)


@pytest.mark.parametrize(
    "number", ["1e999999", "-1e400", "1" * 5000], ids=["huge", "negative", "digits"]
)
async def test_an_example_python_cannot_hold_fails_once_before_any_provider_call(
    number: str,
) -> None:
    api, llm = NumberApi(number), LLM()
    with pytest.raises(FatalError, match="number"):
        await execute(api, llm, "{{inputs.x}}")
    assert llm.calls == []
    assert api.batches == []


async def test_a_number_python_holds_in_full_runs_the_target() -> None:
    api, llm = NumberApi("1e-999999"), LLM()
    assert await execute(api, llm, "{{inputs.x}}") == {"run_id": RUN}
    assert llm.calls[0][0] == [{"role": "user", "content": "0.0"}]


async def test_target_reads_the_pinned_example_and_writes_its_granted_trace() -> None:
    api, llm = Api(), LLM()
    assert await execute(api, llm) == {"run_id": RUN}
    messages, params = llm.calls[0]
    assert messages == [{"role": "user", "content": "2+2"}]
    assert params["top_p"] == 0.5
    assert params["seed"] == 17
    assert params["stop"] == ["END"]
    assert params["max_tokens"] == 8
    batch = api.batches[0]
    root, child = batch["post"]
    patch = batch["patch"][0]
    for run in (root, child, patch):
        assert run["session_id"] == PROJECT
        assert "session_name" not in run
        assert run["reference_example_id"] == EXAMPLE
        assert run["trace_id"] == RUN
        assert "orrery_job_id" not in run["extra"]["metadata"]
    assert root["start_time"] == "2026-10-29T01:00:00.000000Z"
    assert root["inputs"] == {"q": "2+2"}
    assert root["extra"]["metadata"]["orrery_target_job_id"] == "job"
    assert child["outputs"]["usage_metadata"]["total_tokens"] == 3
    assert patch["outputs"] == {"output": "4"}


async def test_missing_variable_is_a_completed_error_without_a_provider_call() -> None:
    api, llm = Api(), LLM()
    result = await execute(api, llm, "{{inputs.missing}}")
    assert result["run_id"] == RUN
    assert "missing" in result["error"]
    assert not llm.calls
    assert len(api.batches[0]["post"]) == 1
    assert api.batches[0]["patch"][0]["error"] == result["error"]


async def test_transient_failures_write_no_sticky_error() -> None:
    api, llm = Api(), LLM(RetryableError("provider unavailable"))
    with pytest.raises(RetryableError):
        await execute(api, llm)
    assert not api.batches


async def test_provider_refusal_is_traced_and_completed_for_evaluation() -> None:
    api, llm = Api(), LLM(ProviderRefusedError("provider answered 400"))
    result = await execute(api, llm)
    assert result == {"run_id": RUN, "error": "provider answered 400"}
    assert api.batches[0]["post"][1]["error"] == result["error"]


async def test_rendering_stops_at_the_prompt_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    import importlib

    module = importlib.import_module("orrery_worker.kinds.run_experiment_target")
    monkeypatch.setattr(module, "MAX_PROMPT_BYTES", 4)
    api, llm = Api(), LLM()
    result = await execute(api, llm, "{{inputs.q}}{{inputs.q}}")
    assert "byte limit" in result["error"]
    assert not llm.calls
