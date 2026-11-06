"""OPS-009: 10,000 distinct HTTP inputs cannot create unbounded metric labels."""

from __future__ import annotations

import asyncio
import os
import subprocess
import time
from collections.abc import Iterator
from pathlib import Path

import httpx
import pytest

pytestmark = pytest.mark.e2e


def http_series(text: str) -> set[str]:
    return {line.split(" ", 1)[0] for line in text.splitlines() if line.startswith("orrery_http_")}


@pytest.fixture
def metrics_server(orrery_endpoint: str) -> Iterator[str]:
    """An independent process registry with no supervised worker requests."""
    assert httpx.get(f"{orrery_endpoint}/healthz", timeout=5).text == "ok"
    root = Path(__file__).resolve().parents[3]
    process = subprocess.Popen(
        [
            str(root / "target/debug/orrery"),
            "--role",
            "all",
            "--migrate",
            "false",
            "--listen",
            "127.0.0.1:42094",
            "--otlp-grpc-listen",
            "127.0.0.1:42095",
            "--worker-command",
            "",
        ],
        cwd=root,
        env=os.environ,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(100):
            assert process.poll() is None, "metrics process exited before startup"
            try:
                if httpx.get("http://127.0.0.1:42094/healthz", timeout=1).text == "ok":
                    break
            except httpx.TransportError:
                pass
            time.sleep(0.1)
        else:
            pytest.fail("metrics process startup deadline exceeded")
        yield "http://127.0.0.1:42094"
    finally:
        process.terminate()
        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
    assert process.returncode == 0


def test_acceptance_ten_thousand_paths_methods_and_headers_keep_http_series_bounded(
    metrics_server: str,
) -> None:
    async def exercise() -> None:
        async with httpx.AsyncClient(base_url=metrics_server, timeout=20) as http:

            async def rejected(index: int) -> None:
                # Warm the two route classes, then vary every request value.
                method = f"CUSTOM{index}" if index % 2 == 0 else "GET"
                path = (
                    f"/api/v1/unknown-{index}"
                    if index % 2 == 0
                    else f"/api/v1/runs/not-uuid-{index}"
                )
                response = await http.request(
                    method,
                    path,
                    headers={
                        "x-request-id": f"cardinality-{index}",
                        "x-arbitrary-label": f"value-{index}",
                    },
                )
                assert response.status_code == 404
                assert response.headers["x-request-id"] == f"cardinality-{index}"
                if index % 2:
                    assert response.json()["error"]["code"] == "not_found"

            await rejected(-2)
            await rejected(-1)
            # Scraping itself adds a bounded GET /metrics series.
            assert (await http.get("/metrics")).status_code == 200
            before = await http.get("/metrics")
            assert before.status_code == 200
            expected = http_series(before.text)
            assert expected
            assert any('method="OTHER"' in item for item in expected)
            assert any('route="/api/v1/runs/{run_id}"' in item for item in expected)
            for first in range(0, 10_000, 50):
                await asyncio.gather(*(rejected(index) for index in range(first, first + 50)))
            after = await http.get("/metrics")
            assert after.status_code == 200
            assert after.text.endswith("# EOF\n")
            assert http_series(after.text) == expected
            for prefix in ["CUSTOM", "cardinality-", "not-uuid-", "unknown-", "value-"]:
                assert prefix not in after.text
            # Counts, unlike series cardinality, must increase for both classes.
            assert after.text != before.text

    asyncio.run(exercise())


@pytest.mark.xfail(
    strict=True, reason="B2-OPS-001 / OPS-004: unknown root path response loses request ID"
)
def test_acceptance_root_fallback_keeps_request_id(orrery_endpoint: str) -> None:
    """OPS-004 applies to errors and unknown root paths as well as /api/v1."""
    with httpx.Client(base_url=orrery_endpoint, timeout=20) as http:
        known = http.get("/api/v1/not-an-endpoint", headers={"x-request-id": "known-control"})
        assert known.status_code == 404
        assert known.json()["error"]["code"] == "not_found"
        assert known.headers["x-request-id"] == "known-control"
        unknown = http.request(
            "CUSTOM", "/acceptance-not-a-route", headers={"x-request-id": "fallback-control"}
        )
        assert unknown.status_code == 404
        assert unknown.content == b""
        assert unknown.headers.get("x-request-id") == "fallback-control"
