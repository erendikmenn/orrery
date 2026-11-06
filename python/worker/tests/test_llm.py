import httpx
import pytest
from fake_orrery import JOB_KEY

from orrery_worker.jobs import FatalError, RetryableError
from orrery_worker.llm import (
    CredentialUnusableError,
    LeaseEndedError,
    ProviderRefusedError,
    ProxyProvider,
)

# Async tests run on asyncio through anyio's pytest plugin (httpx's
# dependency), so the suite needs no async test plugin of its own.
pytestmark = pytest.mark.anyio


def provider(handler: object) -> ProxyProvider:
    http = httpx.AsyncClient(transport=httpx.MockTransport(handler))  # type: ignore[arg-type]
    return ProxyProvider(http, "http://orrery/api/v1/worker/llm", JOB_KEY)


async def test_a_call_goes_to_the_proxy_with_the_job_key() -> None:
    seen: list[httpx.Request] = []

    def answer(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(
            200,
            json={
                "model": "fake/model",
                "choices": [{"message": {"content": "OK"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 1},
            },
        )

    result = await provider(answer).chat(
        [{"role": "user", "content": "hi"}], max_tokens=4, temperature=0
    )
    assert result.content == "OK"
    assert result.usage.prompt_tokens == 5
    assert result.usage.completion_tokens == 1
    request = seen[0]
    assert request.url.path == "/api/v1/worker/llm/chat/completions"
    assert request.headers["authorization"] == f"Bearer {JOB_KEY}"
    # The proxy picks the job's model.
    assert b'"model"' not in request.content
    assert JOB_KEY not in repr(provider(answer))


@pytest.mark.parametrize(
    ("status", "error", "retry_after"),
    [
        (429, RetryableError, 9.0),
        (502, RetryableError, None),
        (504, RetryableError, None),
        (422, FatalError, None),
        (403, FatalError, None),
        (401, LeaseEndedError, None),
    ],
)
async def test_proxy_answers_become_job_errors(
    status: int, error: type[Exception], retry_after: float | None
) -> None:
    headers = {"retry-after": "9"} if retry_after else {}

    def answer(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            status, json={"error": {"code": "x", "message": "m"}}, headers=headers
        )

    with pytest.raises(error) as raised:
        await provider(answer).chat([{"role": "user", "content": "hi"}])
    if isinstance(raised.value, RetryableError):
        assert raised.value.retry_after == retry_after


async def test_a_422_without_a_provider_status_is_an_unusable_credential() -> None:
    def answer(request: httpx.Request) -> httpx.Response:
        return httpx.Response(422, json={"error": {"code": "unprocessable", "message": "m"}})

    with pytest.raises(CredentialUnusableError):
        await provider(answer).chat([{"role": "user", "content": "hi"}])


async def test_timeouts_retry_and_garbage_does_not() -> None:
    def slow(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("slow")

    with pytest.raises(RetryableError, match="timed out"):
        await provider(slow).chat([{"role": "user", "content": "hi"}])

    def garbage(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json={"nothing": True})

    with pytest.raises(FatalError, match="not a chat completion"):
        await provider(garbage).chat([{"role": "user", "content": "hi"}])


async def test_a_provider_refusal_is_told_apart_from_other_refusals() -> None:
    def refused(request: httpx.Request) -> httpx.Response:
        body = {"error": {"code": "unprocessable", "message": "x"}}
        if b"json_schema" in request.content:
            body["error"]["details"] = {"provider_status": 400}
        return httpx.Response(422, json=body)

    with pytest.raises(ProviderRefusedError) as raised:
        await provider(refused).chat(
            [{"role": "user", "content": "hi"}], response_format={"type": "json_schema"}
        )
    assert "400" in str(raised.value)
    with pytest.raises(FatalError) as other:
        await provider(refused).chat([{"role": "user", "content": "hi"}])
    assert not isinstance(other.value, ProviderRefusedError)
