"""Exported rows must keep failed attempts visible and omit local run details."""

import hashlib
import json
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from export_robustness import export


def run(root: Path, run_id: str, **manifest: Any) -> Path:
    directory = root / run_id
    directory.mkdir()
    fields = {"run_id": run_id, "scenario": "C-PG-01", "seed": 1, "cleanup": "complete"}
    (directory / "manifest.json").write_text(json.dumps(fields | manifest))
    return directory


def test_finding_row_links_evidence_and_omits_local_details(tmp_path: Path) -> None:
    directory = run(
        tmp_path,
        "20261105T000000Z-a",
        result="finding",
        findings=["ingest_status_contract"],
        workspace="private-workspace",
        ports={"ORRERY_HTTP_PORT": 1},
        ledger_summary={"statuses": {"500": 1}, "contract_violations": [{"req": "r"}]},
        audit={"acknowledged_operations": 0, "violations": [], "unexported": True},
    )
    (directory / "ledger.jsonl").write_text("{}\n")
    (directory / "canaries.jsonl").write_text(
        json.dumps({"run": "bad", "contract_ok": False}) + "\n" + json.dumps({"contract_ok": True})
    )
    output = tmp_path / "results.jsonl"

    export(tmp_path, output)

    text = output.read_text()
    row = json.loads(text)
    assert row["statuses"] == {"500": 1}
    assert row["status_violations"] == [{"req": "r"}]
    assert row["canary_violations"] == [{"run": "bad", "contract_ok": False}]
    assert row["audit"] == {
        "acknowledged_operations": 0,
        "archive_records": None,
        "violations": [],
    }
    assert row["evidence_sha256"]["ledger.jsonl"] == hashlib.sha256(b"{}\n").hexdigest()
    assert "private-workspace" not in text
    assert "ORRERY_HTTP_PORT" not in text


def test_attempt_without_a_verdict_stays_visible_without_measurements(tmp_path: Path) -> None:
    run(
        tmp_path,
        "20261105T000000Z-b",
        result="infrastructure_error",
        phase="archive-audit",
        error={"phase": "archive-audit", "category": "RemoteDisconnected"},
        ledger_summary={"statuses": {"202": 1}},
    )
    output = tmp_path / "results.jsonl"

    (row,) = export(tmp_path, output)

    assert row["result"] == "infrastructure_error"
    assert row["error"]["category"] == "RemoteDisconnected"
    assert row["verdict_valid"] is False
    assert "statuses" not in row


def test_run_far_beyond_its_fault_schedule_has_no_valid_verdict(tmp_path: Path) -> None:
    run(
        tmp_path,
        "20261105T000000Z-d",
        result="finding",
        findings=["ingest_status_contract"],
        parameters={"fault_seconds": 45},
        timings={"fault_duration_seconds": 37054.2},
        ledger_summary={"statuses": {"202": 1}},
    )
    run(
        tmp_path,
        "20261105T000000Z-e",
        result="passed",
        parameters={"fault_seconds": 5},
        timings={"fault_duration_seconds": 16.8},
    )
    output = tmp_path / "results.jsonl"

    overrun, ordinary = export(tmp_path, output)

    assert overrun["verdict_valid"] is False
    assert overrun["fault_duration_seconds"] == 37054.2
    assert "statuses" not in overrun
    assert ordinary["verdict_valid"] is True


def test_runs_before_the_catalog_parameters_are_not_exported(tmp_path: Path) -> None:
    run(tmp_path, "20261029T164130Z-c", result="passed")
    output = tmp_path / "results.jsonl"

    assert export(tmp_path, output) == []
    assert output.read_text() == ""
