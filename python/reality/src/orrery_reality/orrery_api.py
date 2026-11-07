"""The public read and setup API, without credentials: the stack runs in local mode."""

import json
import time
from typing import Any
from uuid import uuid4

import httpx

from .stack import DIRECTORY

RETRY_WAITS_S = (1.0, 2.0, 4.0, 8.0, 16.0, 30.0)
RETRIES = DIRECTORY / "read-retries.jsonl"


class Patient(httpx.BaseTransport):
    """A busy host: reads have a deadline of 2.7 s, and orrery answers 503 past it.

    A check wants what orrery holds, not how the machine was doing, so it asks again. Every
    wait is written down, and a read that stays refused comes back as the 503 it is.
    """

    def __init__(self, inner: httpx.BaseTransport | None = None) -> None:
        self.inner = inner or httpx.HTTPTransport()

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        for wait in RETRY_WAITS_S:
            response = self.inner.handle_request(request)
            if response.status_code != 503:
                return response
            response.read()
            response.close()
            _note(request, wait)
            time.sleep(wait)
        return self.inner.handle_request(request)

    def close(self) -> None:
        self.inner.close()


def _note(request: httpx.Request, wait: float) -> None:
    RETRIES.parent.mkdir(parents=True, exist_ok=True)
    row = {"at_us": time.time_ns() // 1000, "path": request.url.path, "wait_s": wait}
    with RETRIES.open("a", encoding="utf-8") as log:
        log.write(json.dumps(row) + "\n")


def patient_client(endpoint: str, timeout: float) -> httpx.Client:
    return httpx.Client(base_url=endpoint, trust_env=False, timeout=timeout, transport=Patient())


class Orrery:
    def __init__(self, endpoint: str) -> None:
        self.client = patient_client(endpoint, 60)

    def close(self) -> None:
        self.client.close()

    def _json(self, response: httpx.Response) -> dict[str, Any]:
        response.raise_for_status()
        value = response.json()
        if not isinstance(value, dict):
            raise ValueError("expected a JSON object")
        return value

    def post(self, workspace: str, path: str, body: dict[str, Any]) -> dict[str, Any]:
        response = self.client.post(
            "/api/v1" + path, json=body, headers={"x-workspace-id": workspace}
        )
        return self._json(response)

    def put(self, workspace: str, path: str, body: dict[str, Any]) -> dict[str, Any]:
        response = self.client.put(
            "/api/v1" + path, json=body, headers={"x-workspace-id": workspace}
        )
        return self._json(response)

    def get(self, workspace: str, path: str, **params: str) -> dict[str, Any]:
        response = self.client.get(
            "/api/v1" + path, params=params, headers={"x-workspace-id": workspace}
        )
        return self._json(response)

    def workspace(self, name: str) -> str:
        unique = f"{name}-{uuid4().hex[:8]}"
        return str(self._json(self.client.post("/api/v1/workspaces", json={"name": unique}))["id"])

    def project(self, workspace: str, name: str) -> str:
        response = self.client.post(
            "/api/v1/projects", json={"name": name}, headers={"x-workspace-id": workspace}
        )
        return str(self._json(response)["id"])

    def session(self, workspace: str, project_id: str, name: str) -> None:
        """A project with a given id: what a replay needs when the bytes name that id."""
        response = self.client.post(
            "/langsmith/sessions",
            json={"id": project_id, "name": name},
            headers={"x-tenant-id": workspace},
        )
        response.raise_for_status()

    def tree(self, workspace: str, trace_id: str) -> dict[str, Any]:
        response = self.client.get(
            f"/api/v1/traces/{trace_id}", headers={"x-workspace-id": workspace}
        )
        return self._json(response)

    def run(self, workspace: str, run_id: str) -> dict[str, Any]:
        response = self.client.get(f"/api/v1/runs/{run_id}", headers={"x-workspace-id": workspace})
        return self._json(response)

    def payload(self, workspace: str, run_id: str, field: str) -> Any:
        response = self.client.get(
            f"/api/v1/runs/{run_id}/payloads/{field}", headers={"x-workspace-id": workspace}
        )
        response.raise_for_status()
        return response.json()

    def langsmith_run(self, workspace: str, run_id: str) -> dict[str, Any]:
        response = self.client.get(f"/langsmith/runs/{run_id}", headers={"x-tenant-id": workspace})
        return self._json(response)

    def all_runs(
        self, workspace: str, project_id: str, start: str, end: str
    ) -> list[dict[str, Any]]:
        """Every run of a project in a time range, following the cursor to its end."""
        body: dict[str, Any] = {
            "project_ids": [project_id],
            "time_range": {"from": start, "to": end},
            "limit": 200,
        }
        runs: list[dict[str, Any]] = []
        while True:
            response = self.client.post(
                "/api/v1/runs/query", json=body, headers={"x-workspace-id": workspace}
            )
            page = self._json(response)
            runs.extend(page.get("items", []))
            cursor = page.get("next_cursor")
            if not cursor:
                return runs
            body["cursor"] = cursor
