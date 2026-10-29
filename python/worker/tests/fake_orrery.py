"""A fake orrery for the worker's tests: the worker API and the LLM
proxy as an ``httpx.MockTransport``, recording every call."""

from __future__ import annotations

import json
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

import httpx

JOB_KEY = "orrj_00000000000000000000000000000001_1_secretsecretsecretsecretsecretsecretsec"
TOKEN = "orrw_abcdefghijkl_" + "t" * 43


def job(job_id: str = "job-1", kind: str = "credential_check", **payload: Any) -> dict[str, Any]:
    """A ``LeasedJob`` of the worker API."""
    return {
        "id": job_id,
        "workspace_id": "ws-1",
        "kind": kind,
        "payload": payload or {"model": "fake/model", "max_tokens": 4, "prompt": "hi"},
        "status": "leased",
        "priority": "interactive",
        "attempts": 1,
        "max_attempts": 3,
        "run_after": "2026-10-29T00:00:00.000000Z",
        "locked_until": "2026-10-29T00:01:00.000000Z",
        "idempotency_key": f"key-{job_id}",
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "llm_calls": 0},
        "created_at": "2026-10-29T00:00:00.000000Z",
        "updated_at": "2026-10-29T00:00:00.000000Z",
        "job_key": JOB_KEY,
    }


@dataclass
class FakeOrrery:
    """Answers the worker API from queues of canned answers."""

    leases: list[list[dict[str, Any]]] = field(default_factory=list)
    """Lease answers, in order; an empty lease when they run out."""
    heartbeat_status: int = 200
    completion_status: int = 200
    chat: Callable[[httpx.Request], httpx.Response] | None = None
    calls: list[tuple[str, str, dict[str, Any]]] = field(default_factory=list)
    lease_errors: list[int] = field(default_factory=list)
    """Statuses the next lease requests get before the canned answers."""

    def transport(self) -> httpx.MockTransport:
        return httpx.MockTransport(self.handle)

    def handle(self, request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content) if request.content else {}
        path = request.url.path
        self.calls.append((path, request.headers.get("authorization", ""), body))
        if path.endswith("/worker/jobs/lease"):
            if self.lease_errors:
                status = self.lease_errors.pop(0)
                return httpx.Response(
                    status,
                    json={"error": {"code": "unavailable", "message": "x"}},
                    headers={"retry-after": "0"},
                )
            jobs = self.leases.pop(0) if self.leases else []
            return httpx.Response(200, json={"jobs": jobs})
        if path.endswith("/heartbeat"):
            if self.heartbeat_status != 200:
                return httpx.Response(
                    self.heartbeat_status, json={"error": {"code": "conflict", "message": "x"}}
                )
            return httpx.Response(200, json={"locked_until": "2026-10-29T00:02:00.000000Z"})
        if path.endswith(("/complete", "/fail")):
            if self.completion_status != 200:
                return httpx.Response(
                    self.completion_status, json={"error": {"code": "x", "message": "x"}}
                )
            return httpx.Response(200, json={"status": "succeeded"})
        if path.endswith("/worker/llm/chat/completions") and self.chat is not None:
            return self.chat(request)
        return httpx.Response(404, json={"error": {"code": "not_found", "message": "x"}})

    def reports(self) -> list[tuple[str, dict[str, Any]]]:
        """The completions and failures, in order."""
        return [
            (path.rsplit("/", 1)[-1], body)
            for path, _, body in self.calls
            if path.endswith(("/complete", "/fail"))
        ]


def chat_ok(request: httpx.Request) -> httpx.Response:
    """A chat completion answering OK."""
    return httpx.Response(
        200,
        json={
            "model": "fake/model",
            "choices": [{"message": {"role": "assistant", "content": "OK"}}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 1},
        },
    )
