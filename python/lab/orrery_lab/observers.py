"""Block observers beyond per-app reconciliation: drift, late re-reads, secret hygiene."""

from __future__ import annotations

import base64
import json
import math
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
SERVER_ERROR = re.compile(r'^orrery_http_requests_total\{.*status="5\d\d"')
# Counters that stay at zero in a healthy block; any rise is an alarm.
ALARM_COUNTERS = {
    "http_5xx": SERVER_ERROR,
    "ingest_failed": re.compile(r'^orrery_ingest_requests_total\{.*result="(?!ok")'),
    "ingest_rejected": re.compile(r"^orrery_ingest_rejected_operations_total(?:\{|$)"),
    "memory_budget_rejections": re.compile(r"^orrery_memory_budget_rejections_total(?:\{|$)"),
    "writer_insert_retries": re.compile(r"^orrery_writer_insert_retries_total(?:\{|$)"),
}
METRIC_TYPES = {
    "orrery_http_requests": "counter",
    "orrery_ingest_requests": "counter",
    "orrery_ingest_rejected_operations": "counter",
    "orrery_memory_budget_rejections": "counter",
    "orrery_memory_budget_reserved_bytes": "gauge",
    "orrery_writer_insert_retries": "counter",
}
# Labelled rejection families are absent until their first event. These four
# anchors are present after the lab's controls have generated real traffic.
REQUIRED_FAMILIES = {
    "orrery_http_requests",
    "orrery_ingest_requests",
    "orrery_memory_budget_reserved_bytes",
    "orrery_writer_insert_retries",
}
RESERVED = "orrery_memory_budget_reserved_bytes"
LABEL_PAIR = re.compile(r'[A-Za-z_][A-Za-z0-9_]*="(?:[^"\\\n]|\\["\\n])*"')
SAMPLE_KEY = re.compile(
    r"[A-Za-z_:][A-Za-z0-9_:]*(?:\{(?:"
    + LABEL_PAIR.pattern
    + r"(?:,"
    + LABEL_PAIR.pattern
    + r")*)?\})?"
)
METRIC_LABELS = {
    "orrery_http_requests_total": {"method", "route", "status"},
    "orrery_ingest_requests_total": {"protocol", "result"},
    "orrery_ingest_rejected_operations_total": {"reason"},
    "orrery_memory_budget_rejections_total": {"budget"},
    RESERVED: {"budget"},
    "orrery_writer_insert_retries_total": set(),
}


def metric_identity(key: str) -> tuple[str, tuple[tuple[str, str], ...]]:
    """Validate the pinned exporter's key syntax and monitored label schema."""
    if not SAMPLE_KEY.fullmatch(key):
        raise ValueError("lab metrics have a malformed sample key")
    metric, _, encoded = key.partition("{")
    labels = {}
    for pair in LABEL_PAIR.finditer(encoded[:-1]):
        label, _, value = pair.group().partition("=")
        if label in labels:
            raise ValueError("lab metrics have duplicate labels")
        labels[label] = value
    required = METRIC_LABELS.get(metric)
    if required is not None:
        if set(labels) != required or any(value == '""' for value in labels.values()):
            raise ValueError("lab metrics have incompatible labels")
        if metric == "orrery_http_requests_total" and not re.fullmatch(
            r'"[1-9][0-9]{2}"', labels["status"]
        ):
            raise ValueError("lab metrics have an incompatible HTTP status")
    return metric, tuple(sorted(labels.items()))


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


def checked_metrics(text: str) -> dict[str, float]:
    """Reject absent, truncated or incompatible telemetry before treating it as zero."""
    if not text.rstrip().endswith("# EOF"):
        raise ValueError("lab metrics are incomplete")
    declared = {}
    seen: set[tuple[str, tuple[tuple[str, str], ...]]] = set()
    samples: dict[str, float] = {}
    for line in text.splitlines():
        if line.startswith("# TYPE "):
            fields = line.split()
            if len(fields) != 4 or fields[2] in declared:
                raise ValueError("lab metrics have an invalid family declaration")
            declared[fields[2]] = fields[3]
        elif line and not line.startswith("#"):
            name, _, value = line.rpartition(" ")
            identity = metric_identity(name)
            try:
                number = float(value)
            except ValueError:
                raise ValueError("lab metrics have a malformed sample") from None
            if identity in seen:
                raise ValueError("lab metrics have duplicate samples")
            seen.add(identity)
            samples[name] = number
    if not REQUIRED_FAMILIES.issubset(declared):
        raise ValueError("lab metrics are missing required families")
    for family in ("orrery_http_requests_total", "orrery_ingest_requests_total"):
        if not any(value > 0 for key, value in samples.items() if key.startswith(family + "{")):
            raise ValueError("lab metrics are missing the controls' observed traffic")
    for family, kind in METRIC_TYPES.items():
        sample_name = family + "_total" if kind == "counter" else family
        values = [v for key, v in samples.items() if key.partition("{")[0] == sample_name]
        if family in declared or values:
            if declared.get(family) != kind:
                raise ValueError("lab metrics have an incompatible family type")
            if not values:
                raise ValueError("lab metrics are missing declared family samples")
            if any(not math.isfinite(v) or v < 0 or not v.is_integer() for v in values):
                raise ValueError("lab metrics have an invalid counter or byte gauge")
    if "orrery_writer_insert_retries_total" not in samples or any(
        f'{RESERVED}{{budget="{budget}"}}' not in samples for budget in ("ingest", "read")
    ):
        raise ValueError("lab metrics are missing required zero-valued samples")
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
            return checked_metrics(response.read().decode())

    def sample(self) -> list[str]:
        samples = self.read()
        row: dict[str, Any] = {
            "counters": counters(samples),
            "traffic_counters": {
                key: value
                for key, value in samples.items()
                if key.startswith(("orrery_http_requests_total{", "orrery_ingest_requests_total{"))
            },
            "rss_kib": rss_kib(self.pid) if self.pid else None,
            "budget_reserved": sum(
                value for key, value in samples.items() if key.startswith(RESERVED + "{")
            ),
            "server_errors": server_errors(samples),
        }
        previous = self.samples[-1]["counters"] if self.samples else {}
        previous_traffic = self.samples[-1]["traffic_counters"] if self.samples else {}
        self.samples.append(row)
        alarms = [
            f"{name} rose to {value:g}"
            for name, value in row["counters"].items()
            if value > previous.get(name, 0)
        ]
        alarms.extend(
            f"{name} decreased to {value:g}"
            for name, value in row["counters"].items()
            if value < previous.get(name, 0)
        )
        if any(
            row["traffic_counters"].get(name, -1) < value
            for name, value in previous_traffic.items()
        ):
            alarms.append("HTTP/ingest counter series decreased or disappeared")
        return alarms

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
