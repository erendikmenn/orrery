"""Conservation and isolation guards must reject false green campaign results."""

from __future__ import annotations

import json
import sys
import uuid
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from soak import conservation, probes
from soak.common import Stack


def record(status: int | None, retry: int | None = None) -> dict[str, Any]:
    return {
        "schema_version": 1,
        "req": str(uuid.uuid4()),
        "protocol": "single",
        "ops": [{"run": str(uuid.uuid4())}],
        "status": status,
        "retry_after_s": retry,
        "sent_at_us": 100,
        "completed_at_us": 300,
    }


def test_acknowledged_and_rejected_operations_are_distinct(tmp_path: Path) -> None:
    rows = [record(202), record(429, 1), record(503, 2), record(500), record(None), record(503)]
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text("".join(json.dumps(row) + "\n" for row in rows))
    summary = conservation.ledger_summary(ledger, 150, 250)
    assert summary["acknowledged_runs"] == [rows[0]["ops"][0]["run"]]
    assert len(summary["contract_violations"]) == 3
    assert summary["statuses"] == summary["fault_overlap_statuses"]


@pytest.mark.parametrize("fault", ["duplicate", "torn", "batch", "empty"])
def test_ambiguous_or_incomplete_ledger_cannot_pass(tmp_path: Path, fault: str) -> None:
    row = record(202)
    if fault == "batch":
        row["protocol"] = "batch"
    text = json.dumps(row) + "\n"
    text = {"duplicate": text * 2, "torn": text + "{", "empty": ""}.get(fault, text)
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text(text)
    with pytest.raises(ValueError, match=r"duplicate|Expecting|single-create|empty"):
        conservation.ledger_summary(ledger, 150, 250)


def test_readback_requires_matching_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    present, wrong, absent = (str(uuid.uuid4()) for _ in range(3))

    def read(_port: int, path: str, **_kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        run = path.split("/")[-1].split("?")[0]
        if run == present:
            return 200, {}, json.dumps({"id": present}).encode()
        if run == wrong:
            return 200, {}, b'{"id":"incorrect"}'
        return 404, {}, b"{}"

    monkeypatch.setattr(conservation, "request", read)
    result = conservation.check_runs([present, wrong, absent], 30001, 0.05)
    assert result["readable"] == 1
    assert set(result["lost_acknowledged_runs"]) == {wrong, absent}
    assert result["unattempted_runs"] == []
    # Expiring before any read is incomplete measurement, not observed loss.
    result = conservation.check_runs([present], 30001, 0)
    assert result["lost_acknowledged_runs"] == []
    assert result["unattempted_runs"] == [present]
    assert result["readable"] == 0


def test_canary_uses_the_contract_route_and_checks_known_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    known: dict[str, Any] = {}

    def request(_port: int, path: str, **kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        if kwargs.get("method") == "POST":
            assert path == "/langsmith/runs"
            known.update(json.loads(kwargs["body"]))
            return 202, {}, b"{}"
        assert path.startswith("/api/v1/runs/")
        return (
            200,
            {},
            json.dumps(
                {
                    "id": known["id"],
                    "name": known["name"],
                    "outputs": {"value": known["outputs"]},
                }
            ).encode(),
        )

    monkeypatch.setattr(probes, "request", request)
    result = probes.canary({"ORRERY_INGEST_PORT": 30001, "ORRERY_HTTP_PORT": 30002}, "test", 3)
    assert result["contract_ok"]
    assert result["readback_ok"]


@pytest.mark.parametrize("project", ["orrery", "orrery-campaign", "other-123"])
def test_shared_or_unvalidated_project_is_refused(project: str) -> None:
    with pytest.raises(ValueError, match="unsafe compose project"):
        Stack({"COMPOSE_PROJECT_NAME": project})


def test_fault_targets_are_selected_by_exact_project_and_service_labels(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    commands = []

    def command(args: list[str], *, timeout: float = 120) -> str:
        commands.append(args)
        return "abcdef123456\n"

    monkeypatch.setattr(stack, "command", command)
    stack.fault("clickhouse-proxy", {"mode": "cut"})
    assert "label=com.docker.compose.project=orrery-campaign-test-123" in commands[0]
    assert "label=com.docker.compose.service=clickhouse-proxy" in commands[0]
    assert commands[1][:3] == ["docker", "exec", "abcdef123456"]


def test_postgres_probes_use_read_only_transactions(monkeypatch: pytest.MonkeyPatch) -> None:
    stack = Stack(
        {"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123", "ORRERY_TEST_DATABASE": "test"}
    )
    calls = []

    def call(*args: str, timeout: float = 120) -> str:
        calls.append(args)
        return '{"connections":2}'

    monkeypatch.setattr(stack, "call", call)
    assert stack.postgres("SELECT json_build_object('connections',2)") == {"connections": 2}
    assert calls[0][-1].startswith("BEGIN READ ONLY; SET LOCAL statement_timeout=")


def test_subprocess_failure_never_reflects_output(monkeypatch: pytest.MonkeyPatch) -> None:
    import subprocess

    def failed(*args: Any, **kwargs: Any) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess([], 1, "synthetic-private-output", "private-error")

    monkeypatch.setattr(subprocess, "run", failed)
    with pytest.raises(RuntimeError, match="raw output suppressed") as caught:
        Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"}).command(["false"])
    assert "synthetic-private-output" not in str(caught.value)


def test_canary_read_timeout_does_not_reclassify_successful_write(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def request(_port: int, _path: str, **kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        if kwargs.get("method") == "POST":
            return 202, {}, b"{}"
        raise TimeoutError

    monkeypatch.setattr(probes, "request", request)
    result = probes.canary({"ORRERY_INGEST_PORT": 30001, "ORRERY_HTTP_PORT": 30002}, "test", 4)
    assert result["contract_ok"]
    assert result["readback_ok"] is False
    assert result["error"] == "TimeoutError"


def test_cleanup_requires_no_project_resources(monkeypatch: pytest.MonkeyPatch) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    monkeypatch.setattr(stack, "command", lambda _args: "remaining-id")
    with pytest.raises(RuntimeError, match="still owns"):
        stack.assert_empty()


def test_diagnostic_evidence_never_contains_arbitrary_log_values() -> None:
    synthetic = "SYNTHETIC_PRIVATE_LOG_VALUE"
    result = probes.diagnostic_markers("Postgres error: SSLRequest " + synthetic)
    assert result["Postgres error:"] == 1
    assert result["SSLRequest"] == 1
    assert synthetic not in json.dumps(result)
