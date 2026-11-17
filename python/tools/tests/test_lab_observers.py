"""Block observers must alarm on real drift, late changes and leaked keys."""

from __future__ import annotations

import base64
import importlib
import json
import subprocess
import sys
import urllib.parse
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab"))
observers = importlib.import_module("orrery_lab.observers")
runner = importlib.import_module("orrery_lab.runner")

CANARY = "lab-canary-not-a-real-key/0+1"
METRICS = """# TYPE orrery_http_requests counter
orrery_http_requests_total{method="GET",route="/readyz",status="200"} 9
orrery_http_requests_total{method="GET",route="/api/v1/runs/{run_id}",status="500"} 2
orrery_http_requests_total{method="POST",route="/runs",status="503"} 1
orrery_ingest_requests_total{protocol="otlp-http",result="ok"} 4
orrery_ingest_requests_total{protocol="otlp-http",result="decode"} 3
orrery_ingest_rejected_operations_total{reason="schema"} 5
orrery_memory_budget_reserved_bytes{budget="ingest"} 7
not a number
# EOF
"""


def test_metrics_keep_labelled_samples_and_skip_comments() -> None:
    samples = observers.parse_metrics(METRICS)
    assert samples['orrery_ingest_requests_total{protocol="otlp-http",result="ok"}'] == 4
    assert not any(name.startswith("#") for name in samples)
    assert "not a" not in samples


def test_alarm_counters_ignore_healthy_series() -> None:
    samples = observers.parse_metrics(METRICS)
    totals = observers.counters(samples)
    assert totals["http_5xx"] == 3
    assert totals["ingest_failed"] == 3
    assert totals["ingest_rejected"] == 5
    assert totals["writer_insert_retries"] == 0
    assert len(observers.server_errors(samples)) == 2


def drift_with(pages: list[str]) -> Any:
    drift = observers.Drift("http://unused", None)
    drift.read = lambda: observers.parse_metrics(pages.pop(0))
    return drift


def test_drift_alarms_only_when_a_counter_rises() -> None:
    quiet = 'orrery_http_requests_total{method="GET",route="/a",status="200"} 1\n'
    failed = quiet + 'orrery_http_requests_total{method="GET",route="/a",status="500"} 1\n'
    drift = drift_with([quiet, quiet, failed, failed])
    assert drift.sample() == []
    assert drift.sample() == []
    assert drift.sample() == ["http_5xx rose to 1"]
    assert drift.sample() == []
    assert drift.report()["samples"] == 4


def test_drift_report_keeps_first_peak_and_last_memory() -> None:
    drift = observers.Drift("http://unused", None)
    drift.samples = [{"rss_kib": kib} for kib in (10, 30, 20)]
    assert drift.report()["rss_kib"] == {"first": 10, "peak": 30, "last": 20}


def stored_result() -> dict[str, Any]:
    return {
        "app": "lab",
        "runs": [{"id": "run", "parent_run_id": None, "run_type": "llm", "error": False}],
        "usage_audit": {"prompt_tokens": 3},
    }


@pytest.mark.parametrize(
    ("field", "value"), [("parent_run_id", "other"), ("run_type", "chain"), ("error", "boom")]
)
def test_resweep_rejects_a_run_that_changed_later(
    field: str, value: Any, monkeypatch: pytest.MonkeyPatch
) -> None:
    actual = {"parent_run_id": None, "run_type": "llm", "error": None, field: value}
    monkeypatch.setattr(observers.api, "run", lambda endpoint, run_id: actual)
    monkeypatch.setattr(observers, "audit", lambda endpoint, result: result["usage_audit"])
    with pytest.raises(AssertionError):
        observers.resweep("http://unused", [stored_result()])


def test_resweep_rejects_changed_usage_and_counts_clean_runs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    actual = {"parent_run_id": None, "run_type": "llm", "error": None}
    monkeypatch.setattr(observers.api, "run", lambda endpoint, run_id: actual)
    monkeypatch.setattr(observers, "audit", lambda endpoint, result: {"prompt_tokens": 4})
    with pytest.raises(AssertionError):
        observers.resweep("http://unused", [stored_result()])
    monkeypatch.setattr(observers, "audit", lambda endpoint, result: result["usage_audit"])
    assert observers.resweep("http://unused", [stored_result()]) == {"apps": 1, "runs": 1}


@pytest.mark.parametrize(
    ("encoding", "text"),
    [
        ("plain", CANARY),
        ("base64", base64.b64encode(CANARY.encode()).decode()),
        ("base64url", base64.urlsafe_b64encode(CANARY.encode()).decode()),
        ("url", urllib.parse.quote(CANARY, safe="")),
        ("hex", CANARY.encode().hex()),
        ("json", json.dumps(CANARY)),
        ("prefix", "log line " + CANARY[:12]),
        ("plain", CANARY[:9] + "\n" + CANARY[9:]),
    ],
)
def test_secret_scan_finds_every_encoding_without_repeating_it(
    encoding: str, text: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("LAB_CANARY", CANARY)
    path = tmp_path / "server.log"
    path.write_text("before " + text + " after")
    found = observers.scan_secrets([path], ["LAB_CANARY"])
    assert {"file": "server.log", "secret": "LAB_CANARY", "encoding": encoding} in found["hits"]
    assert CANARY not in json.dumps(found)


def test_secret_scan_passes_clean_files_and_counts_what_it_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("LAB_CANARY", CANARY)
    monkeypatch.delenv("LAB_ABSENT", raising=False)
    path = tmp_path / "clean.log"
    path.write_text("nothing here")
    found = observers.scan_secrets([path], ["LAB_CANARY", "LAB_ABSENT"])
    assert found == {"files": 1, "secrets": 1, "hits": []}


def test_failure_reason_prefers_the_child_log_for_a_failed_app(tmp_path: Path) -> None:
    log = tmp_path / "app.log"
    log.write_text("start\nAssertionError: wrong status\n\n")
    assert runner.failure_reason(RuntimeError("x"), log) == "AssertionError: wrong status"
    timeout = subprocess.TimeoutExpired("app", 120)
    assert runner.failure_reason(timeout, log) == "AssertionError: wrong status"
    assert runner.failure_reason(AssertionError("audit"), log) == "AssertionError: audit"


def call(provider: str, prompt: int, completion: int, usd: str) -> dict[str, Any]:
    return {
        "provider": provider,
        "model": "m",
        "usage": {"prompt_tokens": prompt, "completion_tokens": completion},
        "usd": usd,
    }


def test_report_sums_apps_and_the_providers_that_served_them() -> None:
    calls = [call("openai", 3, 1, "0.1"), call("openrouter", 5, 2, "0.2")]
    results = [{"app": "a", "runs": [{}, {}], "calls": calls}]
    failures = [{"app": "b", "cycle": 0, "reason": "x"}]
    apps = runner.per_app(["a", "b"], results, failures)
    assert apps["a"] == {
        "passed": 1,
        "failed": 0,
        "runs": 2,
        "calls": 2,
        "prompt_tokens": 8,
        "completion_tokens": 3,
        "usd": "0.3",
    }
    assert (apps["b"]["passed"], apps["b"]["failed"]) == (0, 1)
    spent = runner.spend(calls)
    assert spent["openai/m"] == {
        "calls": 1,
        "prompt_tokens": 3,
        "completion_tokens": 1,
        "usd": "0.1",
    }
    assert spent["openrouter/m"]["usd"] == "0.2"
