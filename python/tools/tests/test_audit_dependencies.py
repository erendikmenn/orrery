"""An advisory is distinct from a failed scanner or incomplete registry reply."""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import audit_dependencies as audit


@pytest.mark.parametrize("errors", [0, 1])
def test_rust_findings_block_without_echoing_diagnostics(errors: int) -> None:
    output = "\n".join(
        json.dumps(record)
        for record in (
            {"type": "diagnostic", "fields": {"message": "private-source RUSTSEC-2026-0001"}},
            {
                "type": "summary",
                "fields": {
                    "advisories": {"errors": errors, "warnings": 0},
                    "bans": {"errors": 0, "warnings": 2},
                },
            },
        )
    )
    report = audit.cargo_report(output, errors)
    assert report["status"] == ("failed" if errors else "passed")
    assert report["advisory_ids"] == ["RUSTSEC-2026-0001"]
    assert "private-source" not in json.dumps(report)
    with pytest.raises(ValueError, match="status"):
        audit.cargo_report(output, 1 - errors)


@pytest.mark.parametrize("output", ["", "registry unavailable", '{"type":"diagnostic"}', "[]"])
def test_rust_incomplete_report_fails(output: str) -> None:
    with pytest.raises(ValueError, match=r"complete audit|Expecting value"):
        audit.cargo_report(output, 1)


def test_pnpm_findings_are_report_only() -> None:
    output = json.dumps(
        {
            "metadata": {
                "vulnerabilities": {"info": 0, "low": 0, "moderate": 0, "high": 0, "critical": 1}
            },
            "advisories": {
                "1": {
                    "module_name": "fake-package",
                    "severity": "critical",
                    "url": "https://github.com/advisories/GHSA-2345-6789-cfgh",
                    "overview": "private-registry-diagnostic",
                }
            },
        }
    )
    report = audit.pnpm_report(output, 1)
    assert report["status"] == "report-only"
    assert report["findings"][0]["advisory_ids"] == ["GHSA-2345-6789-cfgh"]
    assert "private-registry-diagnostic" not in json.dumps(report)
    with pytest.raises(ValueError, match="status"):
        audit.pnpm_report(output, 0)


@pytest.mark.parametrize("code", [0, 1, 2])
def test_pnpm_query_error_is_not_a_clean_report(code: int) -> None:
    with pytest.raises(ValueError, match="registry"):
        audit.pnpm_report('{"error":{"message":"registry unavailable"}}', code)


@pytest.mark.parametrize("value", [-1, True, "0", None])
def test_malformed_counts_fail(value: object) -> None:
    with pytest.raises(ValueError, match="count"):
        audit.count(value)
