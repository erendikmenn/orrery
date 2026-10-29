"""Fault admission and independent audit must fail closed on lost/corrupt writes."""

from __future__ import annotations

import json
import sys
import uuid
from pathlib import Path
from typing import Any

import pytest
from blake3 import blake3

from orrery_oracle.model.archive import ArchiveRecord
from orrery_oracle.model.events import Envelope, timestamp_us

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from soak import audit, catalog


def test_all_63_chaos_entries_have_deadlines_and_explicit_coverage() -> None:
    paths = list(catalog.CATALOG.glob("*.toml"))
    assert len(paths) == 63
    for path in paths:
        entry = catalog.read_scenario(path.stem)
        assert entry["coverage"]
        assert entry["schedule"]["fault_s"] > 0
        assert entry["load"]["rate"] > 0
        assert bool(entry["blocked_reason"]) == (entry["fault"]["action"] == "blocked")


@pytest.mark.parametrize("deadline", ['"soon"', "nan", "true", "0", "301"])
def test_non_numeric_or_unbounded_deadline_is_refused(tmp_path: Path, deadline: str) -> None:
    source = (catalog.CATALOG / "C-CH-01.toml").read_text()
    (tmp_path / "C-CH-01.toml").write_text(
        source.replace("recovery_deadline_s = 30", "recovery_deadline_s = " + deadline)
    )
    with pytest.raises(ValueError, match="numeric recovery"):
        catalog.read_scenario("C-CH-01", tmp_path)


def fixture(tmp_path: Path) -> tuple[Path, ArchiveRecord, dict[str, Any]]:
    run = str(uuid.uuid4())
    stamp = "2026-10-29T12:00:00.000000Z"
    now = timestamp_us(stamp)
    # UUIDv7 timestamp from the fixed fixture time, no credentials in the fixture.
    request_id = uuid.UUID(int=((now // 1000) << 80) | (7 << 76) | (2 << 62))
    wire = {
        "id": run,
        "trace_id": run,
        "name": "campaign-load",
        "run_type": "chain",
        "dotted_order": "20261029T120000000000Z" + run,
        "start_time": stamp,
        "end_time": stamp,
        "inputs": {"payload": "x"},
        "outputs": {"index": 0, "sequence": 0},
        "tags": ["campaign-loadgen"],
    }
    body = json.dumps(wire, sort_keys=True, separators=(",", ":")).encode()
    record = ArchiveRecord(
        Envelope(request_id, now, uuid.uuid4(), 1, 1), "langsmith-run", "/langsmith/runs", body
    )
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text(
        json.dumps(
            {
                "protocol": "single",
                "status": 202,
                "req": "client-1",
                "sent_at_us": now,
                "completed_at_us": now + 100000,
                "request_blake3": blake3(body).hexdigest(),
                "ops": [{"run": run, "fields": {k: audit.field_hash(v) for k, v in wire.items()}}],
            }
        )
        + "\n"
    )
    actual = {
        **wire,
        "inputs": {"value": wire["inputs"]},
        "outputs": {"value": wire["outputs"]},
        "status": "success",
    }
    return ledger, record, actual


@pytest.mark.parametrize("damage", ["none", "missing_archive", "wrong_value", "wrong_identity"])
def test_audit_joins_body_and_compares_fields(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    damage: str,
) -> None:
    ledger, record, actual = fixture(tmp_path)
    if damage == "wrong_value":
        actual["outputs"] = {"value": {"sequence": 999, "index": 0}}
    if damage == "wrong_identity":
        actual["id"] = str(uuid.uuid4())
    monkeypatch.setattr(audit, "request", lambda *a, **kw: (200, {}, json.dumps(actual).encode()))
    result = audit.audit_single(ledger, [] if damage == "missing_archive" else [record], 45001)
    assert result["acknowledged_operations"] == 1
    assert bool(result["violations"]) == (damage != "none")
    row = json.loads(ledger.read_text())
    row["status"] = 200  # Wrong success status still acknowledges an operation.
    ledger.write_text(json.dumps(row) + "\n")
    assert (
        audit.audit_single(ledger, [] if damage == "missing_archive" else [record], 45001)[
            "acknowledged_operations"
        ]
        == 1
    )


def test_zero_acknowledgements_is_not_a_durability_pass(tmp_path: Path) -> None:
    ledger, record, _ = fixture(tmp_path)
    row = json.loads(ledger.read_text())
    row["status"] = 503
    ledger.write_text(json.dumps(row) + "\n")
    assert audit.audit_single(ledger, [record], 45001)["violations"][0]["invariant"] == "nonvacuity"
