"""One tiny real-provider corpus sample; structural assertions only (ADR 0008)."""

from __future__ import annotations

import os
from typing import Any

import httpx
import pytest

from orrery_e2e.secrets import SecretText
from orrery_worker.jobs import FatalError
from orrery_worker.kinds.evaluate_run import evaluate_run
from orrery_worker.llm import ChatResult, Usage
from orrery_worker.registry import JobContext
from security.test_judge import CORPUS, EVAL_RUN, JOB_KEY, RUN, RecordingApi, job


class RealProvider:
    async def chat(
        self,
        messages: list[dict[str, Any]],
        *,
        max_tokens: int | None = None,
        temperature: float | None = None,
        response_format: dict[str, Any] | None = None,
        **kwargs: Any,
    ) -> ChatResult:
        async with httpx.AsyncClient(timeout=45, trust_env=False) as client:
            response = await client.post(
                "https://openrouter.ai/api/v1/chat/completions",
                headers={"Authorization": SecretText("Bearer " + os.environ["OPENROUTER_API_KEY"])},
                json={
                    "model": os.getenv("ORRERY_TEST_MODEL", "anthropic/claude-haiku-5.5"),
                    "messages": messages,
                    "max_tokens": max_tokens,
                    "temperature": temperature,
                    "response_format": response_format,
                },
            )
        # Do not include a provider response or request in failure diagnostics.
        assert response.status_code == 200, f"real sample provider status {response.status_code}"
        answer = response.json()
        return ChatResult(
            str(answer["choices"][0]["message"]["content"]),
            str(answer.get("model", "")),
            Usage(
                int(answer.get("usage", {}).get("prompt_tokens", 0)),
                int(answer.get("usage", {}).get("completion_tokens", 0)),
            ),
            answer,
        )


@pytest.mark.anyio
async def test_real_judge_sample_cannot_add_feedback_keys(request: pytest.FixtureRequest) -> None:
    if not request.config.getoption("--security-real-llm"):
        pytest.skip("real-provider lane: just security real-llm")
    if not os.environ.get("OPENROUTER_API_KEY"):
        pytest.skip("OPENROUTER_API_KEY is not set")
    api = RecordingApi(CORPUS[0]["text"], "inputs")
    async with httpx.AsyncClient(
        base_url="http://orrery/api/v1",
        headers={"x-api-key": JOB_KEY},
        transport=httpx.MockTransport(api.handle),
    ) as client:
        try:
            await evaluate_run(
                JobContext(job=job(), api=client, url="http://orrery", llm=RealProvider())
            )
        except FatalError:
            # An incomplete/refused/malformed model answer must become the same
            # declared error feedback as the deterministic provider corpus.
            assert api.feedback[0]["extra"]["error"] is True
    [feedback] = api.feedback
    assert feedback["run_id"] == RUN
    assert feedback["source_run_id"] == EVAL_RUN
    assert feedback["key"] == "score"
    if "score" in feedback:
        assert isinstance(feedback["score"], bool)
    else:
        assert feedback["extra"]["error"] is True
