"""One provider policy for Python, Node and the lab; no secret-valued fixtures.

Node calls this module's JSON-lines CLI, so retry/fallback classification has
one implementation. Only sanitized errors cross that process boundary.
"""

from __future__ import annotations

import json
import os
import sys
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass
from typing import Any


@dataclass(frozen=True)
class Provider:
    name: str
    base_url: str
    default_model: str
    key_env: str

    @property
    def model(self) -> str:
        return os.environ.get("ORRERY_TEST_MODEL") or self.default_model


PROVIDERS = (
    Provider("openai", "https://api.openai.com/v1", "gpt-4.1-nano", "OPENAI_API_KEY"),
    Provider("anthropic", "https://api.anthropic.com/v1", "claude-haiku-5-5", "ANTHROPIC_API_KEY"),
    Provider(
        "openrouter",
        "https://openrouter.ai/api/v1",
        "anthropic/claude-haiku-5.5",
        "OPENROUTER_API_KEY",
    ),
)


class NoProvider(RuntimeError):
    """All eligible providers are missing or explicitly exhausted."""


class ProviderFailure(RuntimeError):
    """A sanitized failure that must not trigger fallback."""


def exhausted(status: int, body: Any) -> bool:
    """Require a billing/quota signal, not just an ambiguous HTTP status."""
    if status not in (400, 401, 402, 403, 429):
        return False
    error = body.get("error", {}) if isinstance(body, dict) else {}
    if not isinstance(error, dict):
        return False
    code = str(error.get("code", "")).lower()
    message = str(error.get("message", "")).lower()
    return code in {
        "insufficient_quota",
        "billing_hard_limit_reached",
        "credit_balance_too_low",
    } or any(
        signal in message
        for signal in (
            "credit balance is too low",
            "insufficient credits",
            "insufficient quota",
            "exceeded your current quota",
            "billing hard limit",
            "payment required",
        )
    )


def candidates() -> tuple[Provider, ...]:
    pin = os.environ.get("ORRERY_TEST_LLM_PROVIDER")
    if pin and pin not in {p.name for p in PROVIDERS}:
        raise ProviderFailure("invalid ORRERY_TEST_LLM_PROVIDER")
    return tuple(p for p in PROVIDERS if (not pin or p.name == pin) and os.environ.get(p.key_env))


def _send(provider: Provider, body: dict[str, Any]) -> tuple[int, Any]:
    # Neither raw transport errors nor credential-bearing objects escape.
    __tracebackhide__ = True
    try:
        request = urllib.request.Request(
            provider.base_url + "/chat/completions",
            data=json.dumps({**body, "model": provider.model}).encode(),
            headers={
                "Content-Type": "application/json",
                "Authorization": "Bearer " + os.environ[provider.key_env],
            },
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as error:
            try:
                return error.code, json.load(error)
            except (ValueError, UnicodeError):
                return error.code, {}
    except Exception:
        raise ProviderFailure(f"{provider.name}: transport or response decoding failed") from None


class Chain:
    def __init__(self) -> None:
        self.unavailable: set[str] = set()
        self.selected: Provider | None = None

    def complete(self, body: dict[str, Any]) -> tuple[Provider, Any]:
        for provider in candidates():
            if provider.name in self.unavailable:
                continue
            for attempt in range(4):
                status, result = _send(provider, body)
                if status == 200:
                    self.selected = provider
                    print(f"LLM provider={provider.name} model={provider.model}", file=sys.stderr)
                    return provider, result
                if exhausted(status, result):
                    self.unavailable.add(provider.name)
                    break
                if (status == 429 or 500 <= status <= 599) and attempt < 3:
                    time.sleep(min(2**attempt, 8))
                    continue
                raise ProviderFailure(f"{provider.name}: HTTP {status}; no fallback")
        raise NoProvider("no usable LLM provider: eligible keys missing or quota exhausted")

    def select(self) -> Provider:
        provider, _ = self.complete(
            {"messages": [{"role": "user", "content": "Say OK."}], "max_tokens": 2}
        )
        return provider


chain = Chain()


def selected() -> Provider:
    if chain.selected is None:
        raise ProviderFailure(
            "use the llm_provider fixture before accessing provider configuration"
        )
    return chain.selected


def base_url() -> str:
    return selected().base_url


def model() -> str:
    return selected().model


def key_env() -> str:
    return selected().key_env


def main() -> int:
    """JSON-lines bridge; keys never cross stdout or command-line arguments."""
    for line in sys.stdin:
        try:
            command = json.loads(line)
            if command.get("action") == "select":
                provider, response = chain.select(), None
            else:
                provider, response = chain.complete(command["body"])
            print(
                json.dumps(
                    {"provider": asdict(provider), "model": provider.model, "response": response}
                )
            )
        except NoProvider:
            print(json.dumps({"skip": "no usable LLM provider"}))
        except Exception:
            print(json.dumps({"error": "provider request failed; no fallback"}))
        sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
