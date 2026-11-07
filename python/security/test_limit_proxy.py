"""LIM-039 proxy byte and time boundaries using an entirely local provider."""

from __future__ import annotations

import hashlib
import json
import threading
import time
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httpx
import pytest

from security.stack import Stack, protected
from security.test_credentials import lease, new_job


class Provider(ThreadingHTTPServer):
    response_bytes = 128
    delay = 0.0
    calls = 0


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        pass

    def do_POST(self) -> None:
        provider = self.server
        assert isinstance(provider, Provider)
        self.rfile.read(int(self.headers["content-length"]))
        provider.calls += 1
        time.sleep(provider.delay)
        body = b'{"choices":[{"message":{"content":"ok"}}]}'
        body += b" " * (provider.response_bytes - len(body))
        try:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass


@pytest.fixture(scope="module", params=["default", "lowered"])
def proxy(request: pytest.FixtureRequest) -> Iterator[tuple[Stack, Provider]]:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("default 120s deadline: just security limits")
    lowered = request.param == "lowered"
    service = Stack(
        port_offset=20,
        settings={
            "ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1",
            "ORRERY_LLM_MAX_RESPONSE_BYTES": str(65536 if lowered else 8 << 20),
            "ORRERY_LLM_TIMEOUT_MS": "1000" if lowered else "120000",
        },
    )
    provider = Provider(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    try:
        service.start()
        tenant = service.tenants[0]
        response = service.request(
            tenant,
            "POST",
            "/api/v1/provider-credentials",
            local=True,
            body={
                "name": "local-limit",
                "api_key": "fake-local-provider",
                "base_url": f"http://127.0.0.1:{provider.server_port}/v1",
                "default_model": "fixture",
            },
        )
        assert response.status_code == 201
        credential = protected(response.json())["id"]
        tenant.keys["worker"] = service.admin("create-worker-token", "--name", "limits")["token"]
        new_job(service, tenant, {"llm": {"credential_id": credential, "model": "fixture"}})
        leased = lease(service, tenant)
        tenant.keys["proxy"] = leased["job_key"]
        yield service, provider
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
        service.close()


def call(stack: Stack, payload: bytes, timeout: float = 180) -> httpx.Response:
    return stack.http.post(
        stack.local_endpoint + "/api/v1/worker/llm/chat/completions",
        content=payload,
        headers={"content-type": "application/json", "x-api-key": stack.tenants[0].keys["proxy"]},
        timeout=timeout,
    )


def test_lim039_request_four_mib_and_one_over(proxy: tuple[Stack, Provider]) -> None:
    stack, provider = proxy
    provider.response_bytes = 128
    payload = json.dumps({"messages": [{"role": "user", "content": "x"}]}).encode()
    payload += b" " * ((4 << 20) - len(payload))
    assert call(stack, payload).status_code == 200
    before = stack.snapshot()
    calls = provider.calls
    assert call(stack, payload + b" ").status_code == 413
    assert calls == provider.calls
    assert before == stack.snapshot()


def provider_effects(stack: Stack) -> dict[str, str]:
    """Calls may account usage and touch the used provider credential, nothing else."""
    result = stack.snapshot()
    for table, fields in (
        ("provider_credentials", ["last_used_at"]),
        (
            "jobs",
            ["llm_calls", "prompt_tokens", "completion_tokens", "updated_at", "lease_reserved"],
        ),
    ):
        subtract = "".join("-'" + field + "'" for field in fields)
        value = stack.sql(
            f"SELECT coalesce(jsonb_agg(to_jsonb(t){subtract} ORDER BY id), '[]') FROM {table} t"
        )
        result["pg:" + table] = hashlib.sha256(
            json.dumps(value, sort_keys=True).encode()
        ).hexdigest()
    return result


def test_lim039_response_eight_mib_and_lowered_limit(proxy: tuple[Stack, Provider]) -> None:
    stack, provider = proxy
    maximum = int(stack.env["ORRERY_LLM_MAX_RESPONSE_BYTES"])
    payload = b'{"messages":[{"role":"user","content":"x"}]}'
    for size, expected in [(maximum, 200), (maximum + 1, 502)]:
        provider.response_bytes = size
        before = provider_effects(stack)
        response = call(stack, payload)
        assert before == provider_effects(stack)
        assert response.status_code == expected
        if expected == 200:
            assert len(response.content) == size
        # Provider calls consume job usage; traces, feedback and blobs remain unchanged.
        assert stack.request(stack.tenants[0], "GET", "/healthz").status_code == 200


def test_lim039_total_deadline_default_and_lowered(proxy: tuple[Stack, Provider]) -> None:
    stack, provider = proxy
    provider.response_bytes = 128
    seconds = int(stack.env["ORRERY_LLM_TIMEOUT_MS"]) / 1000
    provider.delay = seconds + 1
    before = provider_effects(stack)
    started = time.monotonic()
    response = call(stack, b'{"messages":[{"role":"user","content":"x"}]}')
    assert response.status_code == 504
    assert seconds <= time.monotonic() - started < seconds + 10
    provider.delay = 0
    assert before == provider_effects(stack)
