"""The thin OpenAI-compatible LLM adapter (ADR 0007), pointed at orrery's
LLM proxy (ADR 0013).

The worker never holds a provider key: it calls
``<orrery>/api/v1/worker/llm/chat/completions`` with the job's key, and
orrery adds the provider's key, enforces the egress policy and the
credential's rate limits, and records the usage. The adapter maps the
proxy's answers to job errors: 429, 502, 503, 504 and timeouts are
retryable (honoring ``Retry-After``); 400, 403, 413 and 422 are not; 401
means the lease ended.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Protocol

import httpx

from orrery_worker.jobs import FatalError, OrreryUnavailableError, RetryableError


@dataclass(frozen=True)
class Usage:
    """Tokens a call used, as the provider reported them."""

    prompt_tokens: int = 0
    completion_tokens: int = 0


@dataclass(frozen=True)
class ChatResult:
    """A chat completion's answer."""

    content: str
    """The first choice's message content."""
    model: str
    usage: Usage
    raw: dict[str, Any]
    """The provider's whole response."""


class LLMProvider(Protocol):
    """What evaluators call models through."""

    async def chat(
        self,
        messages: list[dict[str, Any]],
        *,
        max_tokens: int | None = None,
        temperature: float | None = None,
        response_format: dict[str, Any] | None = None,
        top_p: float | None = None,
        seed: int | None = None,
        stop: list[str] | None = None,
    ) -> ChatResult:
        """One chat completion."""
        ...


class LeaseEndedError(FatalError):
    """The job's lease ended while it called the model."""


class ProviderRefusedError(FatalError):
    """The provider refused the request (a 422 from the proxy naming the
    provider's status): another attempt with the same request will not
    help, another request may."""


class CredentialUnusableError(FatalError):
    """The proxy could not use the job's credential (a 422 naming no provider
    status): it was deleted, cannot be decrypted, or its base URL is refused.
    No provider saw the request, and no attempt with this credential can."""


def _token_count(usage: dict[str, Any], name: str) -> int:
    """One usage count: absent or null is zero, anything but a count is garbage."""
    value = usage.get(name)
    if value is None:
        return 0
    if type(value) is not int or value < 0:
        raise FatalError("the provider's response has malformed usage")
    return value


def _usage(raw: dict[str, Any]) -> Usage:
    usage = raw.get("usage")
    if usage is None:
        return Usage()
    if not isinstance(usage, dict):
        raise FatalError("the provider's response has malformed usage")
    return Usage(
        prompt_tokens=_token_count(usage, "prompt_tokens"),
        completion_tokens=_token_count(usage, "completion_tokens"),
    )


def _retry_after(response: httpx.Response) -> float | None:
    value = response.headers.get("retry-after")
    try:
        return float(value) if value is not None else None
    except ValueError:
        return None


def _code(response: httpx.Response) -> str:
    try:
        error = response.json().get("error", {})
    except (ValueError, AttributeError):
        return "unknown"
    return str(error.get("code", "unknown")) if isinstance(error, dict) else "unknown"


def _provider_status(response: httpx.Response) -> int | None:
    """The upstream status the proxy names when the provider answered."""
    try:
        details = response.json()["error"]["details"]
        status = details.get("provider_status")
    except (ValueError, KeyError, TypeError, AttributeError):
        return None
    return status if isinstance(status, int) else None


class ProxyProvider:
    """An :class:`LLMProvider` over orrery's LLM proxy, for one leased job."""

    def __init__(self, http: httpx.AsyncClient, base_url: str, job_key: str) -> None:
        self._http = http
        self._url = f"{base_url}/chat/completions"
        self._headers = {"Authorization": f"Bearer {job_key}"}

    def __repr__(self) -> str:
        return f"ProxyProvider({self._url!r})"

    async def chat(
        self,
        messages: list[dict[str, Any]],
        *,
        max_tokens: int | None = None,
        temperature: float | None = None,
        response_format: dict[str, Any] | None = None,
        top_p: float | None = None,
        seed: int | None = None,
        stop: list[str] | None = None,
    ) -> ChatResult:
        """One chat completion with the job's model."""
        body: dict[str, Any] = {"messages": messages}
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature
        if response_format is not None:
            body["response_format"] = response_format
        for name, value in (("top_p", top_p), ("seed", seed), ("stop", stop)):
            if value is not None:
                body[name] = value
        # The proxy answers its own provider timeout (504) before the
        # worker's longer one, so no answer at all, like a 503, means orrery
        # itself could not answer: that consumes no attempt (ADR 0039).
        try:
            response = await self._http.post(self._url, json=body, headers=self._headers)
        except httpx.TimeoutException:
            raise OrreryUnavailableError("the LLM call timed out") from None
        except httpx.TransportError as error:
            raise OrreryUnavailableError(
                f"the LLM proxy is unreachable ({type(error).__name__})"
            ) from None
        status = response.status_code
        if status == 200:
            return self._result(response)
        message = f"the LLM proxy answered {status} ({_code(response)})"
        # A local bucket can refuse a call before a provider is contacted.
        # Upstream refusals carry provider_status and still consume attempts.
        if status == 503 or (status == 429 and _provider_status(response) is None):
            raise OrreryUnavailableError(message, _retry_after(response))
        if status in (429, 502, 504):
            raise RetryableError(message, _retry_after(response))
        if status == 401:
            raise LeaseEndedError(message)
        if status == 422 and (provider := _provider_status(response)) is not None:
            raise ProviderRefusedError(f"{message}; the provider answered {provider}")
        if status == 422:
            raise CredentialUnusableError(message)
        raise FatalError(message)

    @staticmethod
    def _result(response: httpx.Response) -> ChatResult:
        try:
            raw = response.json()
            message = raw["choices"][0]["message"]
        except (ValueError, KeyError, IndexError, TypeError):
            raise FatalError("the provider's response is not a chat completion") from None
        content = message.get("content") if isinstance(message, dict) else None
        return ChatResult(
            content=content if isinstance(content, str) else "",
            model=str(raw.get("model", "")),
            usage=_usage(raw),
            raw=raw,
        )
