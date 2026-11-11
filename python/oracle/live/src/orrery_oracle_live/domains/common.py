"""Recorded HTTP transport and fresh-workspace sequence context."""

import base64
import json
import os
import random
import time
from dataclasses import replace
from datetime import UTC, datetime
from typing import Any
from uuid import UUID, uuid4

import httpx

from orrery_oracle.model.ids import Segment, build_dotted_order
from orrery_oracle.report.trace_report import LayerCheck, compare


class Divergence(Exception):
    def __init__(self, check: LayerCheck):
        super().__init__(check.note)
        self.check = check


class Context:
    def __init__(self, endpoint: str, seed: int):
        self.client = httpx.Client(base_url=endpoint, trust_env=False, timeout=35)
        self.seed = seed
        self.random = random.Random(seed)
        self.workspace = ""
        self.log: list[Any] = []
        self.checks: list[LayerCheck] = []
        self.coverage: dict[str, int] = {}
        # Entry points a machine reached through a client other than this context's.
        self.entry_points: set[str] = set()
        self.known: set[str] = set()
        self.error_info: list[dict[str, Any]] = []
        self.secrets: set[str] = set()
        self.project = ""
        self.run_id = str(UUID(int=self.random.getrandbits(128), version=4))
        self.anchor = datetime.now(UTC)

    def check(self, label: str, expected: Any, actual: Any, layer: int = 6) -> None:
        check = compare(layer, expected, actual, note=label)
        self.checks.append(check)
        if check.status == "fail":
            raise Divergence(check)

    def known_check(self, finding: str, label: str, expected: Any, actual: Any, layer: int) -> None:
        """Record a narrowly selected known divergence without suppressing other checks."""
        check = compare(layer, expected, actual, note=f"{finding}: {label}")
        self.checks.append(
            replace(check, status="known_divergence") if check.status == "fail" else check
        )
        if check.status == "fail":
            self.known.add(finding)
            self.hit("known-" + finding)

    def hit(self, name: str) -> None:
        self.coverage[name] = self.coverage.get(name, 0) + 1

    def request(
        self,
        method: str,
        path: str,
        body: Any = None,
        *,
        status: int = 200,
        workspace: str | None = None,
        role: str | None = None,
        headers: dict[str, str] | None = None,
        files: list[Any] | None = None,
    ) -> Any:
        scope = self.workspace if workspace is None else workspace
        scope_header = "X-Tenant-Id" if path.startswith("/langsmith") else "X-Workspace-Id"
        request_headers = {scope_header: scope} if scope else {}
        if role:
            if path.startswith("/langsmith"):
                request_headers["x-api-key"] = os.environ[role]
            else:
                request_headers["Authorization"] = "Bearer " + os.environ[role]
        if headers:
            request_headers.update(headers)
        request = self.client.build_request(
            method,
            path,
            json=body if files is None else None,
            files=files,
            headers=request_headers,
        )
        request.read()
        sent = time.time_ns() // 1000
        record: dict[str, Any] = {
            "method": method,
            "path": path,
            "workspace": scope,
            "role": role,
            "body_base64": base64.b64encode(request.content).decode(),
            "content_type": request.headers.get("content-type"),
            "sent_us": sent,
            "acked_us": None,
            "status": None,
            "response": None,
        }
        self.log.append(record)
        try:
            response = self.client.send(request)
        except httpx.HTTPError as exc:
            record.update(failed_us=time.time_ns() // 1000, transport_error=type(exc).__name__)
            raise
        acked = time.time_ns() // 1000
        answer: Any
        try:
            answer = response.json() if response.content else None
        except ValueError:
            answer = {"text": response.text[:2048]}
        # Credentials go directly to environment slots, before logging or assertion.
        if method == "POST" and path == "/api/v1/api-keys" and response.status_code == 201:
            secret_name = "ORACLE_KEY_" + str(answer["id"]).replace("-", "_")
            os.environ[secret_name] = answer.pop("key")
            self.secrets.add(secret_name)
            answer["secret_role"] = secret_name
        if path == "/api/v1/worker/jobs/lease" and isinstance(answer, dict):
            for job in answer.get("jobs", []):
                secret_name = "ORACLE_JOB_" + job["id"].replace("-", "_")
                os.environ[secret_name] = job.pop("job_key")
                self.secrets.add(secret_name)
                job["secret_role"] = secret_name
        record.update(acked_us=acked, status=response.status_code, response=answer)
        self.check(
            method + " " + path.split("?")[0] + " status",
            status,
            response.status_code,
            1,
        )
        return answer

    def setup(self, name: str, *, run: bool = False) -> None:
        self.workspace = self.request(
            "POST",
            "/api/v1/workspaces",
            {"name": f"oracle-{name}-{uuid4().hex}"},
            status=201,
        )["id"]
        self.project = self.request("POST", "/api/v1/projects", {"name": "oracle"}, status=201)[
            "id"
        ]
        if run:
            self.ingest(self.run_id)

    def ingest(self, run_id: str, **extra: Any) -> None:
        start = int(self.anchor.timestamp() * 1_000_000)
        body = {
            "id": run_id,
            "trace_id": run_id,
            "name": "oracle",
            "run_type": "chain",
            "session_id": self.project,
            "start_time": self.anchor.isoformat(),
            "end_time": self.anchor.isoformat(),
            "inputs": {"input": self.seed},
            "outputs": {"answer": self.seed},
            "dotted_order": build_dotted_order((Segment(start, UUID(run_id)),)),
            **extra,
        }
        self.request("POST", "/langsmith/runs", body, status=202)

    def close(self) -> None:
        self.client.close()
        for name in self.secrets:
            os.environ.pop(name, None)


def compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
