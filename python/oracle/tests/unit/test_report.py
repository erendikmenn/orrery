import json
import subprocess
from dataclasses import replace
from decimal import Decimal
from pathlib import Path

import jsonschema
import pytest

from orrery_oracle.ledger import decode, encode
from orrery_oracle.report.render_html import render
from orrery_oracle.report.replay import replay
from orrery_oracle.report.trace_report import LayerCheck, TraceReport, compare, diff

PACKAGE = Path(__file__).parents[2]
EXAMPLE = PACKAGE / "examples" / "null-overwrite.jsonl"


def test_hand_written_ledger_localizes_null_overwrite():
    records = decode(EXAMPLE.read_text())
    report, explanation = replay(
        records, command="orrery-oracle replay-log oplog.jsonl --out report", oplog="oplog.jsonl"
    )
    value = report.to_json()
    assert value["verdict"] == "fail"
    assert value["first_failing_boundary"] == "events→state"
    failed = [layer for layer in value["layers"] if layer["status"] == "fail"]
    assert len(failed) == 1
    assert failed[0]["layer"] == "L5"
    assert failed[0]["diff"] == [
        {"path": "/name", "op": "replace", "expected": "root", "observed": None}
    ]
    assert {layer["layer"] for layer in value["layers"]} == {f"L{i}" for i in range(16)}
    assert "← winner" in explanation
    schema = json.loads(
        (PACKAGE / "src/orrery_oracle/report/schema/trace-report.schema.json").read_text()
    )
    jsonschema.Draft202012Validator(schema).validate(value)
    html = render(report)
    assert "events→state" in html
    assert "UNCHECKED" in html
    assert "script" not in html.lower()


def test_forged_receive_time_fails_before_adopting_server_values():
    records = decode(EXAMPLE.read_text())
    for index, record in enumerate(records):
        if record.kind == "observation" and record.data["layer"] == "L2":
            envelope = {**record.data["envelope"], "received_at": "2026-10-27T13:00:00.000000Z"}
            records[index] = replace(record, data={**record.data, "envelope": envelope})
            break
    report, _ = replay(records, command="repro", oplog="log")
    assert report.to_json()["first_failing_boundary"] == "input→archive"


def test_missing_evidence_is_not_success_and_html_is_inert():
    report = TraceReport(
        "<script>alert(1)</script>", "payload", [], (), "echo '<img onerror=x>'", "log"
    )
    assert report.to_json()["verdict"] == "incomplete"
    html = render(report)
    assert "<script>" not in html
    assert "&lt;script&gt;" in html
    assert "<img" not in html
    assert "Content-Security-Policy" in html
    gap = replace(report, checks=(LayerCheck(5, "spec_gap", note="G1"),))
    assert gap.to_json()["verdict"] == "spec_gap"


def test_diff_distinguishes_absence_null_boolean_and_escapes_json_pointer():
    assert diff({}, {"x": None}) == [{"path": "/x", "op": "add", "observed": None}]
    assert diff({"x": None}, {}) == [{"path": "/x", "op": "remove", "expected": None}]
    assert diff({"a/b~": True}, {"a/b~": 1})[0]["path"] == "/a~1b~0"
    assert compare(5, {"a": 1, "b": 2}, {"b": 2, "a": 1}).status == "pass"


def test_cli_repro_is_standalone_and_deterministic(tmp_path):
    output = tmp_path / "report"
    command = ["orrery-oracle", "replay-log", str(EXAMPLE), "--out", str(output)]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    assert result.returncode == 1  # The demonstration intentionally contains a faulty observation.
    assert "CORE-NULL-01: fail" in result.stdout
    first = (output / "report.json").read_bytes()
    command[2] = str(output / "oplog.jsonl")
    assert subprocess.run(command, capture_output=True, check=False).returncode == 1
    assert (output / "report.json").read_bytes() == first
    assert (output / "report.html").exists()
    assert (output / "merge-trace.txt").exists()


def test_model_digest_mismatch_is_rejected():
    records = decode(EXAMPLE.read_text())
    for index, record in enumerate(records):
        if record.kind == "operation":
            model = {**record.data["model"], "values": {"name": "tampered"}}
            records[index] = replace(record, data={**record.data, "model": model})
            break
    with pytest.raises(ValueError, match="hashes disagree"):
        replay(decode(encode(records)), command="repro", oplog="log")


def test_semantic_numeric_comparison_does_not_turn_g1_into_a_false_failure():
    assert diff({"n": [Decimal("1.0"), Decimal("1e30")]}, {"n": [1, 10**30]}) == []
    assert diff([True], [1])[0]["path"] == "/0"
    assert diff([1], [1, None]) == [{"path": "/1", "op": "add", "observed": None}]
