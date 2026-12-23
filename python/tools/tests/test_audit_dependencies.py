"""An advisory is distinct from a failed scanner or incomplete registry reply."""

from __future__ import annotations

import json
import sys
from dataclasses import replace
from datetime import date, timedelta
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


TODAY = date(2026, 12, 23)
NOTE = audit.AcceptedNoFix(
    lockfile="Cargo.lock",
    ecosystem="crates.io",
    package="old-crate",
    version="0.4.0",
    issues=frozenset({"RUSTSEC-2099-0001"}),
    reviewed=TODAY,
    review_by=TODAY + timedelta(days=90),
)


def rust_output(code: str = "unmaintained", errors: int = 1) -> str:
    """cargo-deny's report of one error on ``old-crate`` 0.4.0, and ``errors`` counted."""
    fields = {
        "severity": "error",
        "code": code,
        "message": "private-source",
        "advisory": {"id": "RUSTSEC-2099-0001"},
        "labels": [{"span": "old-crate 0.4.0 registry+https://github.com/rust-lang/index"}],
    }
    counts = {"advisories": {"errors": errors, "warnings": 0}, "bans": {"errors": 0, "warnings": 0}}
    records = ({"type": "diagnostic", "fields": fields}, {"type": "summary", "fields": counts})
    return "\n".join(json.dumps(record) for record in records)


def test_an_accepted_unmaintained_crate_passes_and_says_so() -> None:
    report = audit.cargo_report(rust_output(), 1, [NOTE], TODAY)
    assert report["status"] == "passed_with_accepted"
    assert report["accepted_no_fix"] == ["RUSTSEC-2099-0001"]
    assert report["checks"]["advisories"]["errors"] == 1
    assert "private-source" not in json.dumps(report)


@pytest.mark.parametrize(
    ("entry", "output"),
    [
        (None, rust_output()),
        (replace(NOTE, version="0.4.1"), rust_output()),
        (replace(NOTE, package="old"), rust_output()),
        (replace(NOTE, issues=frozenset({"RUSTSEC-2099-0002"})), rust_output()),
        (replace(NOTE, review_by=TODAY - timedelta(days=1)), rust_output()),
        (NOTE, rust_output("vulnerability")),
        (NOTE, rust_output("yanked")),
        (NOTE, rust_output(errors=2)),
    ],
    ids=["no-entry", "version", "package", "issue", "expired", "hole", "yanked", "another-error"],
)
def test_anything_but_the_accepted_note_blocks(
    entry: audit.AcceptedNoFix | None, output: str
) -> None:
    report = audit.cargo_report(output, 1, [entry] if entry else [], TODAY)
    assert report["status"] == "failed"


def test_more_accepted_notes_than_counted_errors_is_not_an_audit() -> None:
    lines = rust_output(errors=1).splitlines()
    with pytest.raises(ValueError, match="counts"):
        audit.cargo_report("\n".join([lines[0], *lines]), 1, [NOTE], TODAY)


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
