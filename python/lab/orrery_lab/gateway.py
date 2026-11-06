"""Local test gateway: real provider traffic, shared policy, usage ledger and caps."""

from __future__ import annotations

import json
import os
import threading
import time
import urllib.error
import urllib.request
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from typing import Any

from orrery_e2e import providers

# USD per million tokens; conservative (no cached-input discount). An unknown
# model needs explicit rates, never an inferred zero cost. Sources in README.
# The chain's fallback models use the seed prices of migration 0007, so an
# exhausted first provider does not stop a block for want of a price.
RATES = {
    "gpt-4o-mini": ("0.15", "0.60"),
    "claude-haiku-5-5": ("0.10", "0.50"),
    "anthropic/claude-haiku-5.5": ("0.10", "0.50"),
}


class Budget:
    def __init__(self, limit: str) -> None:
        self.limit = Decimal(limit)
        if not self.limit.is_finite() or not 0 < self.limit <= 12:
            raise ValueError("lab budget must be positive and at most USD 12")
        self.spent = Decimal(0)
        self.calls: list[dict[str, Any]] = []
        self.run_start = Decimal(0)
        self.run_offset = 0
        self.run_limit = Decimal("0.01")

    def start_run(self) -> None:
        self.run_start = self.spent
        self.run_offset = len(self.calls)

    def rates(self, model: str) -> tuple[Decimal, Decimal]:
        rates = RATES.get(model)
        if rates is None:
            rates = (
                os.environ["ORRERY_LAB_INPUT_USD_PER_M"],
                os.environ["ORRERY_LAB_OUTPUT_USD_PER_M"],
            )
        parsed = tuple(Decimal(r) for r in rates)
        if any(not r.is_finite() or r <= 0 for r in parsed):
            raise ValueError("model prices must be positive finite USD per million")
        return parsed[0], parsed[1]

    def reserve(self, body: dict[str, Any], model: str) -> Decimal:
        incoming, outgoing = self.rates(model)
        # UTF-8 bytes upper-bound ordinary BPE tokens; leave additional room
        # for provider message framing and tool definitions. Never trust callers.
        bound = (len(json.dumps(body).encode()) * 2 + 1024) * incoming
        maximum = (bound + 256 * outgoing) / 1_000_000
        if len(self.calls) - self.run_offset >= 10:
            raise RuntimeError("lab per-run call cap reached before provider request")
        if self.spent - self.run_start + maximum > self.run_limit:
            raise RuntimeError("lab per-run spend cap reached before provider request")
        if self.spent + maximum > self.limit:
            raise RuntimeError("lab spend cap reached before provider request")
        self.spent += maximum
        return maximum

    def settle(self, reserved: Decimal, provider: str, model: str, usage: Any) -> None:
        if not isinstance(usage, dict) or not all(
            isinstance(usage.get(k), int) and usage[k] >= 0
            for k in ("prompt_tokens", "completion_tokens")
        ):
            # Keep the reservation charged when usage is missing, and stop.
            raise RuntimeError("provider omitted usable token counts")
        incoming, outgoing = self.rates(model)
        amount = (
            usage["prompt_tokens"] * incoming + usage["completion_tokens"] * outgoing
        ) / 1_000_000
        reported = usage.get("cost")
        if reported is not None:
            amount = Decimal(str(reported))
        if not amount.is_finite() or amount < 0:
            raise RuntimeError("invalid provider cost")
        self.spent += amount - reserved
        self.calls.append(
            {"provider": provider, "model": model, "usage": usage, "usd": str(amount)}
        )
        if self.spent > self.limit:
            raise RuntimeError("provider usage exceeded reserved budget")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(
        self, req: Any, fp: Any, code: Any, msg: Any, headers: Any, newurl: Any
    ) -> None:
        return None


def outgoing(provider: providers.Provider, body: dict[str, Any]) -> dict[str, Any]:
    """The request a provider accepts: its model, and no temperature for Anthropic,
    whose compatible endpoint refuses it for the chain's model."""
    request = {**body, "model": provider.model}
    if provider.name == "anthropic":
        request.pop("temperature", None)
    return request


def upstream(provider: providers.Provider, body: dict[str, Any]) -> tuple[int, bytes]:
    __tracebackhide__ = True
    try:
        request = urllib.request.Request(
            provider.base_url + "/chat/completions",
            data=json.dumps(outgoing(provider, body)).encode(),
            headers={
                "Content-Type": "application/json",
                "Authorization": "Bearer " + os.environ[provider.key_env],
            },
        )
        try:
            with urllib.request.build_opener(NoRedirect).open(request, timeout=60) as response:
                return response.status, response.read(4 * 1024 * 1024)
        except urllib.error.HTTPError as error:
            return error.code, error.read(65536)
    except Exception:
        raise RuntimeError("provider transport failed (details suppressed)") from None


def describe(status: int, body: Any) -> str:
    """A provider's refusal for the failure ledger. Authentication messages can
    quote part of a key, so those keep only their type."""
    error = body.get("error", {}) if isinstance(body, dict) else {}
    if not isinstance(error, dict):
        return "no error object"
    kind = str(error.get("type") or error.get("code") or "unknown")
    return kind if status in (401, 403) else f"{kind}: {str(error.get('message'))[:200]}"


class Gateway(HTTPServer):
    def __init__(self, port: int, budget: Budget, ledger: Path) -> None:
        super().__init__(("127.0.0.1", port), Handler)
        self.budget = budget
        self.ledger = ledger
        self.exhausted: set[str] = set()
        self.thread = threading.Thread(target=self.serve_forever, daemon=True)

    def public_config(self) -> dict[str, str]:
        for provider in providers.candidates():
            if provider.name not in self.exhausted:
                return {"provider": provider.name, "model": provider.model}
        raise providers.NoProvider("no usable LLM provider")

    def complete(self, body: dict[str, Any]) -> bytes:
        body = dict(body)
        body.pop("max_completion_tokens", None)
        body["max_tokens"] = min(int(body.get("max_tokens", 128)), 256)
        if body["max_tokens"] <= 0:
            raise ValueError("max_tokens must be positive")
        if body.get("stream"):
            body["stream_options"] = {"include_usage": True}
        for provider in providers.candidates():
            if provider.name in self.exhausted:
                continue
            for attempt in range(4):
                reserve = self.budget.reserve(body, provider.model)
                status, raw = upstream(provider, body)
                if status == 200:
                    if body.get("stream"):
                        chunks = [
                            json.loads(line[6:])
                            for line in raw.splitlines()
                            if line.startswith(b"data: ") and line[6:] != b"[DONE]"
                        ]
                        usage = next((c["usage"] for c in reversed(chunks) if c.get("usage")), None)
                    else:
                        usage = json.loads(raw).get("usage")
                    self.budget.settle(reserve, provider.name, provider.model, usage)
                    with self.ledger.open("a") as out:
                        out.write(json.dumps(self.budget.calls[-1]) + "\n")
                    return raw
                # An explicit non-success has no successful completion usage.
                self.budget.spent -= reserve
                try:
                    error = json.loads(raw)
                except ValueError:
                    error = {}
                if providers.exhausted(status, error):
                    self.exhausted.add(provider.name)
                    break
                if (status == 429 or 500 <= status <= 599) and attempt < 3:
                    time.sleep(2**attempt)
                    continue
                raise RuntimeError(f"{provider.name}: HTTP {status}; {describe(status, error)}")
        raise providers.NoProvider("no usable LLM provider")


class Handler(BaseHTTPRequestHandler):
    server: Gateway

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def do_GET(self) -> None:
        try:
            payload = json.dumps(self.server.public_config()).encode()
            self.send_response(200)
        except providers.NoProvider:
            payload = b'{"skip":"no usable provider"}'
            self.send_response(503)
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self) -> None:
        try:
            if self.path != "/v1/chat/completions":
                raise ValueError("unsupported local gateway route")
            size = int(self.headers.get("Content-Length", 0))
            if not 0 < size <= 65536:
                raise ValueError("lab input exceeds 64 KiB limit")
            body = json.loads(self.rfile.read(size))
            raw = self.server.complete(body)
            self.send_response(200)
            self.send_header(
                "Content-Type", "text/event-stream" if body.get("stream") else "application/json"
            )
            self.end_headers()
            self.wfile.write(raw)
        except Exception as error:
            with self.server.ledger.with_name("gateway-errors.jsonl").open("a") as out:
                out.write(json.dumps({"error": type(error).__name__, "detail": str(error)}) + "\n")
            self.send_response(502)
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"lab provider request failed or cap reached"}}')
