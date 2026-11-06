"""The lab must reject unpriced or over-budget calls before external I/O."""

from __future__ import annotations

import importlib.util
import sys
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest

spec = importlib.util.spec_from_file_location(
    "lab_gateway", Path(__file__).resolve().parents[2] / "lab/orrery_lab/gateway.py"
)
assert spec
assert spec.loader
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


def test_usage_settlement_replaces_reservation() -> None:
    budget = module.Budget("0.01")
    reservation = budget.reserve({"messages": []}, "gpt-4o-mini")
    assert budget.spent == reservation
    budget.settle(
        reservation, "openai", "gpt-4o-mini", {"prompt_tokens": 100, "completion_tokens": 10}
    )
    assert budget.spent == Decimal("0.000021")
    assert budget.calls[0]["provider"] == "openai"


def test_budget_exhaustion_prevents_next_request() -> None:
    budget = module.Budget("0.000001")
    with pytest.raises(RuntimeError, match="before provider request"):
        budget.reserve({"messages": []}, "gpt-4o-mini")
    assert budget.spent == 0


def test_missing_usage_keeps_reservation_and_stops() -> None:
    budget = module.Budget("0.01")
    reservation = budget.reserve({}, "gpt-4o-mini")
    with pytest.raises(RuntimeError, match="token counts"):
        budget.settle(reservation, "openai", "gpt-4o-mini", None)
    assert budget.spent == reservation


@pytest.mark.parametrize("limit", ["NaN", "Infinity", "-1", "0", "13"])
def test_invalid_budget_fails_closed(limit: str) -> None:
    with pytest.raises(ValueError, match="lab budget"):
        module.Budget(limit)


def test_unknown_model_needs_explicit_positive_prices(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("ORRERY_LAB_INPUT_USD_PER_M", raising=False)
    monkeypatch.delenv("ORRERY_LAB_OUTPUT_USD_PER_M", raising=False)
    with pytest.raises(KeyError):
        module.Budget("1").reserve({}, "unknown")


def test_gateway_switches_on_mid_workload_quota_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import json

    for provider in module.providers.PROVIDERS:
        monkeypatch.setenv(provider.key_env, "fake-test-only")
    monkeypatch.delenv("ORRERY_TEST_LLM_PROVIDER", raising=False)
    monkeypatch.setenv("ORRERY_LAB_INPUT_USD_PER_M", "1")
    monkeypatch.setenv("ORRERY_LAB_OUTPUT_USD_PER_M", "1")
    monkeypatch.setattr(module.time, "sleep", lambda _: None)
    statuses = iter([200, 429, 503, 200])
    calls = []

    def send(provider: Any, body: dict[str, Any]) -> tuple[int, bytes]:
        calls.append(provider.name)
        status = next(statuses)
        data: dict[str, Any] = {"usage": {"prompt_tokens": 1, "completion_tokens": 1}}
        if status == 429:
            data = {"error": {"code": "insufficient_quota"}}
        return status, json.dumps(data).encode()

    monkeypatch.setattr(module, "upstream", send)
    gateway = object.__new__(module.Gateway)
    gateway.budget = module.Budget("1")
    gateway.exhausted = set()
    gateway.ledger = tmp_path / "usage.jsonl"
    gateway.complete({})
    gateway.complete({})
    assert calls == ["openai", "openai", "anthropic", "anthropic"]
    assert [c["provider"] for c in gateway.budget.calls] == ["openai", "anthropic"]


def test_per_run_call_cap_resets_only_between_apps() -> None:
    budget = module.Budget("1")
    for _ in range(10):
        reservation = budget.reserve({}, "gpt-4o-mini")
        budget.settle(
            reservation, "openai", "gpt-4o-mini", {"prompt_tokens": 1, "completion_tokens": 1}
        )
    with pytest.raises(RuntimeError, match="per-run call cap"):
        budget.reserve({}, "gpt-4o-mini")
    budget.start_run()
    assert budget.reserve({}, "gpt-4o-mini") > 0


def test_per_run_spend_cap_prevents_request() -> None:
    budget = module.Budget("1")
    with pytest.raises(RuntimeError, match="per-run spend cap"):
        budget.reserve({"messages": ["x" * 50000]}, "gpt-4o-mini")


def test_every_chain_model_has_a_price() -> None:
    budget = module.Budget("1")
    for provider in module.providers.PROVIDERS:
        incoming, outgoing = budget.rates(provider.default_model)
        assert incoming > 0
        assert outgoing > 0


@pytest.mark.parametrize(
    ("status", "body", "expected"),
    [
        (400, {"error": {"type": "invalid_request", "message": "bad"}}, "invalid_request: bad"),
        (401, {"error": {"type": "auth", "message": "key sk-canary"}}, "auth"),
        (403, {"error": {"code": "denied", "message": "key sk-canary"}}, "denied"),
        (400, {"error": "text"}, "no error object"),
        (500, {}, "unknown: None"),
    ],
)
def test_refusals_are_described_without_authentication_text(
    status: int, body: dict[str, Any], expected: str
) -> None:
    assert module.describe(status, body) == expected


@pytest.mark.parametrize(("name", "kept"), [("anthropic", False), ("openai", True)])
def test_only_anthropic_loses_the_temperature(name: str, kept: bool) -> None:
    provider = next(p for p in module.providers.PROVIDERS if p.name == name)
    request = module.outgoing(provider, {"temperature": 0, "model": "caller"})
    assert ("temperature" in request) is kept
    assert request["model"] == provider.model
