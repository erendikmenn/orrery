"""Red-team round core: the live fixture, the recording client and the generic oracles.

Every secret stays in memory; reports name probes, statuses and hashes, never a
credential. The round's own listeners take fixed offsets in its project's lane
(deploy/ports.toml).
"""

from __future__ import annotations

import base64
import contextlib
import hashlib
import json
import os
import random
import re
import socket
import time
import tomllib
import uuid
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import httpx

from security.stack import Stack, Tenant, protected, timestamp, uid

DOCUMENTED_INGEST = {202, 400, 401, 403, 404, 409, 413, 415, 422, 429, 503}
ROOT = Path(__file__).resolve().parents[3]


def lane_base() -> int:
    """The first port of the lane of ``COMPOSE_PROJECT_NAME`` in deploy/ports.toml."""
    project = os.environ.get("COMPOSE_PROJECT_NAME", "")
    lanes = tomllib.loads((ROOT / "deploy/ports.toml").read_text())["lanes"]
    if project not in lanes:
        raise SystemExit(f"the red-team round needs a project with a lane, not {project!r}")
    return int(lanes[project]["ports"][0])


@dataclass
class Answer:
    status: int
    headers: dict[str, str]
    body: bytes
    elapsed: float

    def json(self) -> Any:
        return json.loads(self.body)

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", "replace")


@dataclass
class Candidate:
    surface: str
    probe: str
    claim: str
    severity: str = "unclassified"
    cwe: str = ""
    repro: dict[str, Any] = field(default_factory=dict)


@dataclass
class Probe:
    surface: str
    name: str
    run: Callable[[], str | None]
    """Returns None when every oracle holds, else the violated claim."""
    cwe: str = ""


class Round:
    def __init__(self, number: int, seed: int, out: Path, settings: dict[str, str]) -> None:
        self.number = number
        self.rng = random.Random(seed)
        self.seed = seed
        self.out = out
        out.mkdir(parents=True, exist_ok=True)
        self.stack = Stack(port_offset=30, settings=settings)
        self.records = (out / "probes.jsonl").open("a")
        self.secrets: list[str] = []
        self.current = ("", "")
        self.violations: list[str] = []
        self.allow_secret = False
        self.base = lane_base()
        self.cleanups: list[Callable[[], None]] = []

    # ---------------------------------------------------------------- fixture
    def start(self) -> None:
        self.stack.start()
        for tenant in self.stack.tenants:
            for value in tenant.keys.values():
                self.secrets.append(str(value))
            self.canary(tenant)
        self.secrets.append("fake-security-canary-not-a-real-key")

    def canary(self, tenant: Tenant) -> None:
        """Content only this tenant ever wrote, so any answer holding it to another
        caller is an existence or content leak."""
        mark = f"CANARY-{tenant.label}-{uuid.uuid4().hex[:12]}"
        tenant.ids["canary"] = mark
        run = uid()
        tenant.ids["canary_run"] = run
        start = timestamp(-30)
        body = {
            "id": run,
            "trace_id": run,
            "name": mark,
            "run_type": "llm",
            "session_name": "security-seed",
            "start_time": start,
            "end_time": timestamp(-29),
            "inputs": {"secret": mark},
            "outputs": {"answer": mark},
            "extra": {"metadata": {"thread_id": tenant.ids["thread_id"], "mark": mark}},
            "tags": [mark],
        }
        answer = self.stack.request(tenant, "POST", "/langsmith/runs", body=body)
        assert answer.status_code == 202, answer.status_code
        self.stack.create(tenant, f"/api/v1/runs/{run}", None, "GET")
        self.stack.create(
            tenant,
            f"/api/v1/datasets/{tenant.ids['dataset_id']}/examples",
            {"examples": [{"inputs": {"q": mark}, "outputs": {"a": mark}}]},
        )

    @contextlib.contextmanager
    def tolerating(self, secret: str) -> Iterator[None]:
        """Answers may hold ``secret`` (one the caller itself sent) while inside;
        every other secret is still a leak."""
        self.secrets.remove(secret)
        try:
            yield
        finally:
            self.secrets.append(secret)

    def close(self) -> None:
        for cleanup in reversed(self.cleanups):
            cleanup()
        self.records.close()
        self.stack.close()

    # ---------------------------------------------------------------- client
    def endpoint(self, local: bool) -> str:
        return self.stack.local_endpoint if local else self.stack.endpoint

    def port(self, local: bool) -> int:
        return int(self.endpoint(local).rsplit(":", 1)[1])

    def send(
        self,
        method: str,
        path: str,
        *,
        headers: dict[str, str] | list[tuple[str, str]] | None = None,
        body: Any = None,
        content: bytes | None = None,
        local: bool = False,
        timeout: float = 40,
        files: Any = None,
    ) -> Answer:
        kwargs: dict[str, Any] = {"headers": headers or {}}
        if content is not None:
            kwargs["content"] = content
        elif body is not None:
            kwargs["json"] = body
        if files is not None:
            kwargs["files"] = files
        started = time.monotonic()
        try:
            response = self.stack.http.request(
                method, self.endpoint(local) + path, timeout=timeout, **kwargs
            )
            answer = Answer(
                response.status_code,
                {k.lower(): v for k, v in response.headers.items()},
                response.content,
                time.monotonic() - started,
            )
        except httpx.TimeoutException:
            answer = Answer(-1, {}, b"", time.monotonic() - started)
        except (httpx.LocalProtocolError, UnicodeEncodeError):
            # httpx will not send some hostile header values (padding, empty); send the
            # same request as raw bytes instead.
            pairs = list(headers.items()) if isinstance(headers, dict) else list(headers or [])
            payload = (
                content
                if content is not None
                else (json.dumps(body).encode() if body is not None else b"")
            )
            lines = [
                f"{method} {path} HTTP/1.1",
                f"Host: 127.0.0.1:{self.port(local)}",
                "Connection: close",
            ]
            lines += [f"{name}: {value}" for name, value in pairs]
            if body is not None and content is None:
                lines.append("Content-Type: application/json")
            lines.append(f"Content-Length: {len(payload)}")
            return self.raw(
                local, ("\r\n".join(lines) + "\r\n\r\n").encode("utf-8") + payload, timeout
            )
        except httpx.TransportError as error:
            answer = Answer(0, {"transport-error": type(error).__name__}, b"", 0.0)
        self.observe(method, path, answer)
        return answer

    def raw(self, local: bool, data: bytes, timeout: float = 15) -> Answer:
        """Bytes as given; the first answer's status, headers and body."""
        started = time.monotonic()
        chunks = b""
        with socket.create_connection(("127.0.0.1", self.port(local)), timeout=timeout) as sock:
            with contextlib.suppress(OSError):
                sock.sendall(data)
            try:
                while True:
                    piece = sock.recv(65536)
                    if not piece:
                        break
                    chunks += piece
                    if b"\r\n\r\n" in chunks:
                        head, _, rest = chunks.partition(b"\r\n\r\n")
                        length = re.search(rb"(?im)^content-length:\s*(\d+)", head)
                        if length and len(rest) >= int(length[1]):
                            break
                        if not length and b"chunked" not in head.lower():
                            break
            except (TimeoutError, OSError):
                pass
        head, _, rest = chunks.partition(b"\r\n\r\n")
        status = 0
        headers: dict[str, str] = {}
        if head.startswith(b"HTTP/"):
            lines = head.split(b"\r\n")
            status = int(lines[0].split(b" ", 2)[1])
            for line in lines[1:]:
                name, _, value = line.partition(b":")
                headers[name.decode("latin-1").strip().lower()] = value.decode("latin-1").strip()
        answer = Answer(status, headers, rest, time.monotonic() - started)
        self.observe("RAW", data[:60].decode("latin-1", "replace"), answer)
        return answer

    def observe(self, method: str, path: str, answer: Answer) -> None:
        surface, probe = self.current
        self.records.write(
            json.dumps(
                {
                    "round": self.number,
                    "surface": surface,
                    "probe": probe,
                    "method": method,
                    "path": redact(path, self.secrets)[:300],
                    "status": answer.status,
                    "ms": round(answer.elapsed * 1000, 1),
                    "body_sha256": hashlib.sha256(answer.body).hexdigest()[:16],
                }
            )
            + "\n"
        )
        if answer.status == 500 or (
            500 < answer.status < 600
            and answer.status
            not in (
                502,
                503,
                504,
            )
        ):
            self.violations.append(
                f"{method} {redact(path, self.secrets)[:120]} answered {answer.status}"
            )
        if answer.status == -1:
            self.violations.append(
                f"{method} {redact(path, self.secrets)[:120]} hung past the client deadline"
            )
        if not self.allow_secret:
            leaked = leaks(answer, self.secrets)
            if leaked:
                self.violations.append(
                    f"{method} {redact(path, self.secrets)[:120]} echoed a secret ({leaked})"
                )

    # ---------------------------------------------------------------- helpers
    def key_headers(self, tenant: Tenant, key: str = "valid") -> dict[str, str]:
        return {"x-api-key": str(tenant.keys[key])}

    def tenant(self, label: str) -> Tenant:
        return next(t for t in self.stack.tenants if t.label == label)

    def victim_digest(self, tenant: Tenant) -> str:
        """Every stored row and blob of one workspace, hashed."""
        snapshot = self.stack.snapshot(tenant.ids["workspace_id"])
        pg = {k: v for k, v in snapshot.items() if k.startswith("pg:")}
        workspace = tenant.ids["workspace_id"]
        ch = {}
        for table in self.stack.ch_tables:
            columns = {
                row["name"]
                for row in self.stack.ch(
                    "SELECT name FROM system.columns WHERE database=currentDatabase() "
                    f"AND table='{table}' FORMAT JSONEachRow"
                )
            }
            if "workspace_id" not in columns:
                continue
            rows = sorted(
                json.dumps(row, sort_keys=True)
                for row in self.stack.ch(
                    f"SELECT * FROM {table} WHERE toString(workspace_id)='{workspace}' "
                    "FORMAT JSONEachRow"
                )
            )
            ch[table] = hashlib.sha256("\n".join(rows).encode()).hexdigest()
        blobs = {k: v for k, v in snapshot.items() if k.startswith("blob:") and workspace in k}
        return hashlib.sha256(json.dumps([pg, ch, blobs], sort_keys=True).encode()).hexdigest()

    def healthy(self) -> str | None:
        for local in (False, True):
            answer = self.send("GET", "/langsmith/info", local=local)
            if answer.status != 200:
                return f"/langsmith/info answered {answer.status} (local={local})"
        for process in self.stack.processes:
            if process.poll() is not None:
                return "a server process exited"
        return None

    def log_findings(self, since: dict[str, int]) -> list[str]:
        """ERROR lines, panics and lines that are not one JSON object, since `since`."""
        found = []
        for mode in ("local", "api-key", "sandbox"):
            path = self.stack.directory / f"{mode}.jsonl"
            if not path.exists():
                continue
            data = path.read_bytes()
            start = since.get(mode, 0)
            for line in data[start:].split(b"\n"):
                if not line:
                    continue
                try:
                    record = json.loads(line)
                except ValueError:
                    text = redact(line.decode("utf-8", "replace"), self.secrets)[:160]
                    found.append(f"{mode}: a log line is not JSON: {text}")
                    continue
                if not isinstance(record, dict):
                    found.append(f"{mode}: a log line is not an object")
                    continue
                level = str(record.get("level", "")).upper()
                text = json.dumps(record)
                if level == "ERROR" or "panicked" in text:
                    found.append(f"{mode}: {level}: {redact(text, self.secrets)[:300]}")
                if any(secret in text for secret in self.secrets if len(secret) >= 12):
                    found.append(f"{mode}: a log line holds a secret")
        return found

    def log_offsets(self) -> dict[str, int]:
        return {
            mode: (self.stack.directory / f"{mode}.jsonl").stat().st_size
            for mode in ("local", "api-key", "sandbox")
            if (self.stack.directory / f"{mode}.jsonl").exists()
        }

    def worker_token(self, name: str) -> str:
        token = str(self.stack.admin("create-worker-token", "--name", name)["token"])
        self.secrets.append(token)
        return token

    def job(
        self, tenant: Tenant, grants: dict[str, Any] | None = None, kind: str | None = None
    ) -> str:
        identifier = uid()
        workspace = tenant.ids["workspace_id"]
        kind = kind or ("rt_" + uuid.uuid4().hex[:20])
        encoded = json.dumps(grants or {}).replace("'", "''")
        self.stack.sql(
            "INSERT INTO jobs (id,workspace_id,kind,idempotency_key,fairness_key,grants) VALUES "
            f"('{identifier}','{workspace}','{kind}','{identifier}','{workspace}','{encoded}')"
        )
        return kind

    def lease(
        self, token: str, kind: str, worker_id: str = "redteam", local: bool = False
    ) -> dict[str, Any]:
        self.allow_secret = True
        try:
            answer = self.send(
                "POST",
                "/api/v1/worker/jobs/lease",
                headers={"authorization": f"Bearer {token}"},
                body={
                    "worker_id": worker_id,
                    "kinds": [kind],
                    "max_jobs": 1,
                    "wait_seconds": 0,
                    "lease_seconds": 600,
                },
                local=local,
            )
        finally:
            self.allow_secret = False
        assert answer.status == 200, answer.status
        [job] = answer.json()["jobs"]
        self.secrets.append(job["job_key"])
        return dict(job)


def redact(text: str, secrets: list[str]) -> str:
    for secret in secrets:
        if secret and len(secret) >= 8:
            text = text.replace(secret, "[secret]")
    return text


def encodings(secret: str) -> list[str]:
    raw = secret.encode()
    return [
        secret,
        base64.b64encode(raw).decode().rstrip("="),
        base64.urlsafe_b64encode(raw).decode().rstrip("="),
        raw.hex(),
        httpx.QueryParams({"x": secret}).get("x") or secret,
    ]


def leaks(answer: Answer, secrets: list[str]) -> str:
    haystack = answer.body.decode("latin-1") + "\n" + json.dumps(answer.headers)
    for secret in secrets:
        if len(secret) < 12:
            continue
        # The secret part of orrery credentials is after the last underscore.
        parts = [secret, secret.rsplit("_", 1)[-1]] if secret.startswith("orr") else [secret]
        for part in parts:
            if len(part) < 12:
                continue
            for form in encodings(part):
                if form and form in haystack:
                    return "sha256:" + hashlib.sha256(secret.encode()).hexdigest()[:12]
    return ""


def multipart_body(parts: list[tuple[str, bytes, str]], boundary: str = "rtboundary") -> bytes:
    out = b""
    for name, data, media in parts:
        out += (
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{name}"\r\n'
            f"Content-Type: {media}\r\n"
            f"\r\n"
        ).encode()
        out += data + b"\r\n"
    return out + f"--{boundary}--\r\n".encode()


def run_body(run_id: str | None = None, **extra: Any) -> dict[str, Any]:
    run_id = run_id or uid()
    start = timestamp(-5)
    body = {
        "id": run_id,
        "trace_id": run_id,
        "name": "redteam",
        "run_type": "chain",
        "session_name": "redteam",
        "start_time": start,
        "end_time": timestamp(-4),
        "inputs": {"q": "x"},
        "outputs": {"a": "y"},
    }
    body.update(extra)
    return body


__all__ = [
    "DOCUMENTED_INGEST",
    "Answer",
    "Candidate",
    "Probe",
    "Round",
    "multipart_body",
    "protected",
    "run_body",
    "timestamp",
    "uid",
]
