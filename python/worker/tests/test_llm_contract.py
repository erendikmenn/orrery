"""The LLM proxy adapter's wire format and error mapping, the leased job's
JSON, and the kind registry's rules."""

from __future__ import annotations

import datetime
import json
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY, job

from orrery_worker.jobs import (
    FatalError,
    JobError,
    LeasedJob,
    OrreryUnavailableError,
    RetryableError,
)
from orrery_worker.llm import (
    ChatResult,
    CredentialUnusableError,
    LeaseEndedError,
    ProviderRefusedError,
    ProxyProvider,
    Usage,
    _code,
    _provider_status,
    _retry_after,
    _token_count,
    _usage,
)
from orrery_worker.registry import JobContext, Registry

pytestmark = pytest.mark.anyio

URL = "http://orrery/api/v1/worker/llm"
OK = {
    "model": "fake/model",
    "choices": [{"message": {"content": "hello"}}],
    "usage": {"prompt_tokens": 2, "completion_tokens": 3},
}


class Proxy:
    def __init__(self, response: httpx.Response | Exception) -> None:
        self.response = response
        self.request: httpx.Request | None = None

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.request = request
        if isinstance(self.response, Exception):
            raise self.response
        return self.response

    def provider(self) -> ProxyProvider:
        http = httpx.AsyncClient(transport=httpx.MockTransport(self))
        return ProxyProvider(http, URL, JOB_KEY)

    @property
    def sent(self) -> dict[str, Any]:
        assert self.request is not None
        return dict(json.loads(self.request.content))


MESSAGES = [{"role": "user", "content": "hi"}]


@pytest.mark.parametrize(
    ("kwargs", "extra"),
    [
        ({}, {}),
        ({"max_tokens": 5}, {"max_tokens": 5}),
        ({"temperature": 0}, {"temperature": 0}),
        (
            {"response_format": {"type": "json_object"}},
            {"response_format": {"type": "json_object"}},
        ),
        ({"top_p": 0.5}, {"top_p": 0.5}),
        ({"seed": 0}, {"seed": 0}),
        ({"stop": []}, {"stop": []}),
    ],
    ids=["none", "max_tokens", "temperature", "response_format", "top_p", "seed", "stop"],
)
async def test_only_the_options_given_are_sent(
    kwargs: dict[str, Any], extra: dict[str, Any]
) -> None:
    proxy = Proxy(httpx.Response(200, json=OK))
    await proxy.provider().chat(MESSAGES, **kwargs)
    assert proxy.sent == {"messages": MESSAGES, **extra}


async def test_a_call_posts_to_chat_completions_with_the_job_key() -> None:
    proxy = Proxy(httpx.Response(200, json=OK))
    result = await proxy.provider().chat(MESSAGES)
    assert proxy.request is not None
    assert proxy.request.method == "POST"
    assert str(proxy.request.url) == f"{URL}/chat/completions"
    assert proxy.request.headers["authorization"] == f"Bearer {JOB_KEY}"
    assert result == ChatResult(content="hello", model="fake/model", usage=Usage(2, 3), raw=OK)


def test_the_repr_shows_the_url_and_never_the_key() -> None:
    text = repr(ProxyProvider(httpx.AsyncClient(), URL, JOB_KEY))
    assert text == f"ProxyProvider('{URL}/chat/completions')"


@pytest.mark.parametrize(
    "response",
    [
        {"choices": [{"message": {"content": None}}]},
        {"choices": [{"message": {"content": ["parts"]}}]},
        {"choices": [{"message": "text"}]},
    ],
    ids=["null", "list", "message-not-object"],
)
async def test_non_text_content_is_empty_text(response: dict[str, Any]) -> None:
    result = await Proxy(httpx.Response(200, json=response)).provider().chat(MESSAGES)
    assert result.content == ""
    assert result.model == ""
    assert result.usage == Usage()
    assert result.raw == response


@pytest.mark.parametrize(
    "response",
    [
        httpx.Response(200, text="not json"),
        httpx.Response(200, json={"choices": []}),
        httpx.Response(200, json=[1]),
        httpx.Response(200, json={"choices": "x"}),
        httpx.Response(200, json={"choices": [{"text": "no message"}]}),
    ],
    ids=["not-json", "no-choices", "not-object", "choices-string", "no-message"],
)
async def test_anything_else_in_a_200_is_not_a_chat_completion(response: httpx.Response) -> None:
    with pytest.raises(FatalError) as raised:
        await Proxy(response).provider().chat(MESSAGES)
    assert str(raised.value) == "the provider's response is not a chat completion"
    assert type(raised.value) is FatalError
    assert raised.value.__cause__ is None


@pytest.mark.parametrize(
    ("status", "error"),
    [
        (429, OrreryUnavailableError),
        (502, RetryableError),
        (503, OrreryUnavailableError),
        (504, RetryableError),
        (500, FatalError),
        (400, FatalError),
        (403, FatalError),
        (413, FatalError),
        (401, LeaseEndedError),
        (422, CredentialUnusableError),
    ],
)
async def test_each_status_is_its_job_error_and_says_so(status: int, error: type[JobError]) -> None:
    """AC:QUE-014 / WRK-018: classify retry causes without charging local throttles."""
    response = httpx.Response(status, json={"error": {"code": "c"}}, headers={"retry-after": "12"})
    with pytest.raises(error) as raised:
        await Proxy(response).provider().chat(MESSAGES)
    assert type(raised.value) is error
    assert str(raised.value) == f"the LLM proxy answered {status} (c)"
    if isinstance(raised.value, RetryableError):
        assert raised.value.retry_after == 12.0


async def test_provider_throttling_still_consumes_a_job_attempt() -> None:
    """AC:QUE-014 / K3: distinguish the provider's refusal from local buckets."""
    response = httpx.Response(
        429,
        json={"error": {"code": "overloaded", "details": {"provider_status": 429}}},
        headers={"retry-after": "7"},
    )
    with pytest.raises(RetryableError) as raised:
        await Proxy(response).provider().chat(MESSAGES)
    assert type(raised.value) is RetryableError
    assert raised.value.retry_after == 7.0
    assert str(raised.value) == "the LLM proxy answered 429 (overloaded)"


async def test_a_refusal_names_the_providers_status() -> None:
    response = httpx.Response(
        422, json={"error": {"code": "c", "details": {"provider_status": 400}}}
    )
    with pytest.raises(ProviderRefusedError) as raised:
        await Proxy(response).provider().chat(MESSAGES)
    assert type(raised.value) is ProviderRefusedError
    assert str(raised.value) == "the LLM proxy answered 422 (c); the provider answered 400"


async def test_a_timeout_is_retryable_with_a_plain_message() -> None:
    with pytest.raises(RetryableError) as raised:
        await Proxy(httpx.ReadTimeout("slow")).provider().chat(MESSAGES)
    assert str(raised.value) == "the LLM call timed out"
    assert raised.value.retry_after is None
    assert raised.value.__cause__ is None


async def test_an_unreachable_proxy_is_retryable_and_names_the_failure() -> None:
    with pytest.raises(RetryableError) as raised:
        await Proxy(httpx.ConnectError("no")).provider().chat(MESSAGES)
    assert str(raised.value) == "the LLM proxy is unreachable (ConnectError)"
    assert raised.value.__cause__ is None


def test_token_counts_are_counts() -> None:
    assert _token_count({"n": 4}, "n") == 4
    assert _token_count({"n": 0}, "n") == 0
    assert _token_count({"n": None}, "n") == 0
    assert _token_count({}, "n") == 0
    for bad in ("3", 1.5, True, -1):
        with pytest.raises(FatalError) as raised:
            _token_count({"n": bad}, "n")
        assert str(raised.value) == "the provider's response has malformed usage"


def test_usage_reads_prompt_and_completion_tokens() -> None:
    assert _usage({"usage": {"prompt_tokens": 1, "completion_tokens": 2}}) == Usage(1, 2)
    assert _usage({}) == Usage()
    assert _usage({"usage": None}) == Usage()
    with pytest.raises(FatalError) as raised:
        _usage({"usage": "lots"})
    assert str(raised.value) == "the provider's response has malformed usage"


@pytest.mark.parametrize(("value", "expected"), [("3", 3.0), ("2.5", 2.5), ("later", None)])
def test_retry_after_seconds(value: str, expected: float | None) -> None:
    assert _retry_after(httpx.Response(429, headers={"retry-after": value})) == expected


def test_retry_after_absent() -> None:
    assert _retry_after(httpx.Response(429)) is None


@pytest.mark.parametrize(
    ("response", "code"),
    [
        (httpx.Response(400, json={"error": {"code": "x"}}), "x"),
        (httpx.Response(400, json={"error": {"code": 3}}), "3"),
        (httpx.Response(400, json={"error": {}}), "unknown"),
        (httpx.Response(400, json={"error": "s"}), "unknown"),
        (httpx.Response(400, json={}), "unknown"),
        (httpx.Response(400, json=[]), "unknown"),
        (httpx.Response(400, text="no"), "unknown"),
    ],
    ids=["code", "number", "no-code", "string", "no-error", "list", "not-json"],
)
def test_the_proxy_error_code(response: httpx.Response, code: str) -> None:
    assert _code(response) == code


@pytest.mark.parametrize(
    ("response", "status"),
    [
        (httpx.Response(422, json={"error": {"details": {"provider_status": 400}}}), 400),
        (httpx.Response(422, json={"error": {"details": {"provider_status": "400"}}}), None),
        (httpx.Response(422, json={"error": {"details": {}}}), None),
        (httpx.Response(422, json={"error": {"details": "x"}}), None),
        (httpx.Response(422, json={"error": {}}), None),
        (httpx.Response(422, json={"error": "x"}), None),
        (httpx.Response(422, json=[]), None),
        (httpx.Response(422, text="not json"), None),
    ],
    ids=["int", "string", "absent", "not-object", "no-details", "error-string", "list", "not-json"],
)
def test_the_provider_status_is_read_or_absent(
    response: httpx.Response, status: int | None
) -> None:
    assert _provider_status(response) == status


def test_a_retryable_error_keeps_its_delay() -> None:
    error = RetryableError("busy", 1.5)
    assert str(error) == "busy"
    assert error.retry_after == 1.5
    assert error.retryable is True
    assert RetryableError("busy").retry_after is None
    assert FatalError("no").retryable is False
    assert FatalError("no").retry_after is None


def test_a_leased_job_reads_every_field_of_the_schema() -> None:
    data = {
        **job("job-9", kind="evaluate_run", answer=1),
        "attempts": 3,
        "max_attempts": 7,
        "first_leased_at": "2026-10-29T00:00:30.000000Z",
    }
    leased = LeasedJob.from_json(data)
    assert leased == LeasedJob(
        id="job-9",
        workspace_id="ws-1",
        kind="evaluate_run",
        payload={"answer": 1},
        attempt=3,
        idempotency_key="key-job-9",
        locked_until=datetime.datetime(2026, 10, 29, 0, 1, tzinfo=datetime.UTC),
        job_key=JOB_KEY,
        max_attempts=7,
        first_leased_at=datetime.datetime(2026, 10, 29, 0, 0, 30, tzinfo=datetime.UTC),
    )
    assert JOB_KEY not in repr(leased)


def test_a_leased_job_tolerates_absent_optional_fields() -> None:
    data = job()
    for name in ("payload", "locked_until", "max_attempts", "first_leased_at"):
        data[name] = None
    leased = LeasedJob.from_json(data)
    assert leased.payload == {}
    assert leased.locked_until is None
    assert leased.max_attempts == 1
    assert leased.first_leased_at is None


@pytest.mark.parametrize("kind", ["a", "ab_1", "a1"])
def test_lowercase_identifiers_are_kinds(kind: str) -> None:
    registry = Registry()
    registry.register(kind, handler)
    assert registry.handler(kind) is handler


@pytest.mark.parametrize("kind", ["é", "_a", "aé", "a b"])
def test_other_text_is_not_a_kind(kind: str) -> None:
    with pytest.raises(ValueError, match=r"^a job kind is a lowercase identifier$"):
        Registry().register(kind, handler)


def test_a_second_registration_names_the_kind() -> None:
    registry = Registry()
    registry.register("k", handler)
    with pytest.raises(ValueError, match=r"^the kind k is registered already$"):
        registry.register("k", handler)


async def handler(context: JobContext) -> dict[str, Any]:
    return {}
