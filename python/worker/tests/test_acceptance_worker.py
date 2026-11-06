"""B-2 worker setting boundaries and malformed proxy-response regressions."""

from __future__ import annotations

import httpx
import pytest

from orrery_worker.jobs import FatalError
from orrery_worker.llm import ProxyProvider
from orrery_worker.settings import Settings, SettingsError

# Obviously fake; no test reads a real provider or worker secret.
TOKEN = "orrw_abcdefghijkl_fake-acceptance-token"
RANGES = [
    ("CONCURRENCY", "concurrency", 1, 32),
    ("LEASE_SECONDS", "lease_seconds", 10, 600),
    ("WAIT_SECONDS", "wait_seconds", 0, 20),
    ("SHUTDOWN_GRACE_SECONDS", "shutdown_grace_seconds", 0, 300),
    ("HTTP_TIMEOUT_SECONDS", "http_timeout_seconds", 1, 300),
    ("LLM_TIMEOUT_SECONDS", "llm_timeout_seconds", 1, 900),
]


@pytest.mark.parametrize(("setting", "attribute", "low", "high"), RANGES)
def test_acceptance_worker_setting_inclusive_bounds(
    setting: str, attribute: str, low: int, high: int
) -> None:
    for value in [low, high]:
        parsed = Settings.from_env(
            {"ORRERY_WORKER_TOKEN": TOKEN, f"ORRERY_WORKER_{setting}": str(value)}
        )
        assert getattr(parsed, attribute) == value
        assert TOKEN not in repr(parsed)


@pytest.mark.parametrize(("setting", "attribute", "low", "high"), RANGES)
def test_acceptance_worker_setting_adjacent_refusals(
    setting: str, attribute: str, low: int, high: int
) -> None:
    name = f"ORRERY_WORKER_{setting}"
    for value in [str(low - 1), str(high + 1), "1.5", "false"]:
        with pytest.raises(SettingsError, match=name) as error:
            Settings.from_env({"ORRERY_WORKER_TOKEN": TOKEN, name: value})
        assert TOKEN not in str(error.value)
        assert name in str(error.value)
    assert (
        getattr(Settings.from_env({"ORRERY_WORKER_TOKEN": TOKEN, name: str(low)}), attribute) == low
    )


@pytest.fixture
def anyio_backend() -> str:
    return "asyncio"


@pytest.mark.anyio
@pytest.mark.parametrize(
    "usage", [{"prompt_tokens": "not-a-number"}, [1], {"completion_tokens": {"invalid": 1}}]
)
async def test_acceptance_malformed_usage_is_a_fatal_job_error(usage: object) -> None:
    calls = 0

    def answer(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        return httpx.Response(
            200,
            json={"choices": [{"message": {"content": "OK"}}], "usage": usage},
        )

    async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as http:
        provider = ProxyProvider(http, "http://orrery.invalid/api/v1/worker/llm", "fake-job-key")
        with pytest.raises(FatalError, match="response"):
            await provider.chat([{"role": "user", "content": "tiny"}], max_tokens=1)
        assert calls == 1


@pytest.mark.anyio
@pytest.mark.parametrize(
    ("usage", "expected"),
    [(None, (0, 0)), ({}, (0, 0)), ({"prompt_tokens": 3, "completion_tokens": None}, (3, 0))],
)
async def test_acceptance_absent_usage_counts_are_zero(
    usage: object, expected: tuple[int, int]
) -> None:
    def answer(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json={"choices": [{"message": {"content": "OK"}}], "usage": usage},
        )

    async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as http:
        provider = ProxyProvider(http, "http://orrery.invalid/api/v1/worker/llm", "fake-job-key")
        result = await provider.chat([{"role": "user", "content": "tiny"}], max_tokens=1)
    assert (result.usage.prompt_tokens, result.usage.completion_tokens) == expected
