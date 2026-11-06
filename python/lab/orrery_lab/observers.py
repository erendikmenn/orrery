"""Block observers beyond per-app reconciliation: drift, late re-reads, secret hygiene."""

from __future__ import annotations

import base64
import json
import os
import re
import subprocess
import urllib.parse
import urllib.request
from collections.abc import Iterable
from pathlib import Path
from typing import Any

from orrery_e2e import api

from .audit_usage import audit

SECRET_ENV = ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY")
SERVER_ERROR = re.compile(r'^http_requests_total\{.*status="5\d\d"')
# Counters that stay at zero in a healthy block; any rise is an alarm.
ALARM_COUNTERS = {
    "http_5xx": SERVER_ERROR,
    "ingest_failed": re.compile(r'^ingest_requests_total\{.*result="(?!ok")'),
    "ingest_rejected": re.compile(r"^ingest_rejected_operations_total\b"),
    "memory_budget_rejections": re.compile(r"^memory_budget_rejections_total\b"),
    "writer_insert_retries": re.compile(r"^writer_insert_retries_total\b"),
}


def parse_metrics(text: str) -> dict[str, float]:
    """OpenMetrics sample lines as `name{labels}` -> value."""
    samples = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        name, _, value = line.rpartition(" ")
        try:
            samples[name] = float(value)
        except ValueError:
            continue
    return samples


def counters(samples: dict[str, float]) -> dict[str, float]:
    return {
        name: sum(value for key, value in samples.items() if pattern.search(key))
        for name, pattern in ALARM_COUNTERS.items()
    }


def server_errors(samples: dict[str, float]) -> dict[str, float]:
    """The labelled 5xx series, so an alarm says which route failed."""
    return {key: value for key, value in samples.items() if SERVER_ERROR.search(key)}


def rss_kib(pid: int) -> int | None:
    result = subprocess.run(
        ["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True, check=False
    )
    text = result.stdout.strip()
    return int(text) if result.returncode == 0 and text.isdigit() else None


class Drift:
    """Samples /metrics and server memory once per cycle and flags alarm counters."""

    def __init__(self, endpoint: str, pid: int | None) -> None:
        self.endpoint = endpoint
        self.pid = pid
        self.samples: list[dict[str, Any]] = []

    def read(self) -> dict[str, float]:
        with urllib.request.urlopen(self.endpoint + "/metrics", timeout=5) as response:
            return parse_metrics(response.read().decode())

    def sample(self) -> list[str]:
        samples = self.read()
        row: dict[str, Any] = {
            "counters": counters(samples),
            "rss_kib": rss_kib(self.pid) if self.pid else None,
            "budget_reserved": sum(
                value for key, value in samples.items() if key.startswith("memory_budget_reserved")
            ),
            "server_errors": server_errors(samples),
        }
        previous = self.samples[-1]["counters"] if self.samples else {}
        self.samples.append(row)
        return [
            f"{name} rose to {value:g}"
            for name, value in row["counters"].items()
            if value > previous.get(name, 0)
        ]

    def report(self) -> dict[str, Any]:
        memory = [row["rss_kib"] for row in self.samples if row["rss_kib"] is not None]
        return {
            "samples": len(self.samples),
            "rss_kib": {"first": memory[0], "peak": max(memory), "last": memory[-1]}
            if memory
            else None,
            "final": self.samples[-1] if self.samples else None,
        }


def resweep(endpoint: str, results: list[dict[str, Any]]) -> dict[str, int]:
    """Re-read every reconciled run at the end: nothing may change or disappear later."""
    runs = 0
    for result in results:
        for expected in result["runs"]:
            actual = api.run(endpoint, expected["id"])
            assert actual["parent_run_id"] == expected["parent_run_id"], expected["id"]
            assert actual["run_type"] == expected["run_type"], expected["id"]
            assert bool(actual.get("error")) == expected["error"], expected["id"]
            runs += 1
        assert audit(endpoint, result) == result["usage_audit"], result["app"]
    return {"apps": len(results), "runs": runs}


def _encodings(value: str) -> dict[str, bytes]:
    raw = value.encode()
    return {
        "plain": raw,
        "base64": base64.b64encode(raw).rstrip(b"="),
        "base64url": base64.urlsafe_b64encode(raw).rstrip(b"="),
        "url": urllib.parse.quote(value, safe="").encode(),
        "hex": raw.hex().encode(),
        "json": json.dumps(value)[1:-1].encode(),
        "prefix": raw[:12],
    }


def scan_secrets(paths: Iterable[Path], names: Iterable[str] = SECRET_ENV) -> dict[str, Any]:
    """Search files for provider keys; reports names and places, never a matched value."""
    __tracebackhide__ = True
    needles = [
        (name, encoding, needle)
        for name in names
        if len(os.environ.get(name, "")) >= 12
        for encoding, needle in _encodings(os.environ[name]).items()
    ]
    files = 0
    hits = []
    for path in paths:
        raw = path.read_bytes()
        files += 1
        joined = raw.replace(b"\r", b"").replace(b"\n", b"")
        for name, encoding, needle in needles:
            if needle in raw or needle in joined:
                hits.append({"file": path.name, "secret": name, "encoding": encoding})
    return {"files": files, "secrets": len({n for n, _, _ in needles}), "hits": hits}
