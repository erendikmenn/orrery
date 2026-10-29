"""Opt-in 1,000-example runner benchmark against a local fake provider.

ORRERY_RUNNER_BENCHMARK=1 ORRERY_LLM_ALLOWED_HOSTS=127.0.0.1 \
ORRERY_WORKER_CONCURRENCY=32 scripts/e2e.sh -k runner_benchmark -s --tb=no
"""

from __future__ import annotations

import json
import os
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import langsmith
import pytest

from orrery_e2e import api

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.skipif(
        os.environ.get("ORRERY_RUNNER_BENCHMARK") != "1", reason="opt-in runner benchmark"
    ),
]


class Provider(ThreadingHTTPServer):
    request_queue_size = 128
    daemon_threads = True


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    calls = 0
    lock = threading.Lock()

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def do_POST(self) -> None:
        size = int(self.headers.get("content-length", "0"))
        if self.path != "/v1/chat/completions" or not 0 < size <= 8192:
            self.send_error(400)
            return
        self.rfile.read(size)
        with self.lock:
            type(self).calls += 1
        payload = json.dumps(
            {
                "id": "fake",
                "model": "benchmark",
                "choices": [{"message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            }
        ).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def _post(endpoint: str, path: str, body: Any) -> Any:
    __tracebackhide__ = True
    return api.post(endpoint, path, body, key=os.environ["ORRERY_E2E_API_KEY"])


@pytest.mark.usefixtures("auth_orrery")
def test_runner_benchmark(orrery_endpoint: str) -> None:
    # The local-mode API permits explicitly allowlisted HTTP targets. The
    # supplied API key still scopes this work to the suite's own workspace.
    server = Provider(("127.0.0.1", 0), Handler)
    Handler.calls = 0
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    client = langsmith.Client(
        api_url=f"{orrery_endpoint}/langsmith", api_key=os.environ["ORRERY_E2E_API_KEY"]
    )
    suffix = uuid.uuid4().hex[:12]
    cleanup: list[str] = []
    try:
        credential = _post(
            orrery_endpoint,
            "/provider-credentials",
            {
                "name": f"benchmark-{suffix}",
                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                "api_key": "sk-fake-benchmark",
            },
        )["id"]
        cleanup.append(f"/provider-credentials/{credential}")
        dataset = client.create_dataset(f"benchmark-{suffix}")
        cleanup.append(f"/datasets/{dataset.id}")
        client.create_examples(
            dataset_id=dataset.id, examples=[{"inputs": {"item": i}} for i in range(1000)]
        )
        started = time.perf_counter()
        experiment = _post(
            orrery_endpoint,
            "/experiments",
            {
                "name": f"benchmark-{suffix}",
                "dataset_id": str(dataset.id),
                "max_concurrency": 100,
                "target": {
                    "kind": "chat_completion",
                    "provider_credential_id": credential,
                    "model": "benchmark",
                    "messages": [{"role": "user", "content": "{{inputs.item}}"}],
                    "max_tokens": 1,
                },
            },
        )
        cleanup.append(f"/projects/{experiment['id']}")
        while experiment["progress"]["state"] != "finished":
            assert time.perf_counter() - started < 300, "benchmark timed out"
            time.sleep(0.2)
            experiment = api.get(
                orrery_endpoint,
                f"/experiments/{experiment['id']}",
                key=os.environ["ORRERY_E2E_API_KEY"],
            )
            assert experiment["progress"]["targets"]["failed"] == 0
        elapsed = time.perf_counter() - started
        assert experiment["progress"]["targets"]["succeeded"] == 1000
        assert Handler.calls == 1000
        print(
            json.dumps(
                {
                    "benchmark": "experiment_runner",
                    "examples": 1000,
                    "seconds": round(elapsed, 3),
                    "examples_per_second": round(1000 / elapsed, 2),
                    "max_concurrency": 100,
                    "worker_concurrency": int(os.environ.get("ORRERY_WORKER_CONCURRENCY", "4")),
                    "provider_calls": Handler.calls,
                }
            )
        )
    finally:
        for path in reversed(cleanup):
            api.delete(orrery_endpoint, path, key=os.environ["ORRERY_E2E_API_KEY"])
        client.close()
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
