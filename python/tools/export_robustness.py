"""Export compact robustness run results from retained, ignored run directories.

Rows contain measurements only. Manifests can name workspaces and ports, and raw
ledgers stay local, so this copies an explicit field list instead of filtering.
The manifest and ledger SHA-256 link each row to its full evidence.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
# Earlier directories predate the catalog's parameters and are not comparable.
FIRST_CATALOG_RUN = "20261029T165032Z"
COPIED = (
    "run_id",
    "scenario",
    "seed",
    "result",
    "git_sha",
    "source_sha256",
    "cleanup",
    "timings",
    "findings",
    "diagnostic_markers",
    "conservation",
    "measurement_warnings",
    "info_probe",
    "canary_summary",
)
AUDIT_FIELDS = ("acknowledged_operations", "archive_records", "violations")
EVIDENCE = ("manifest.json", "ledger.jsonl")
# Fault actions add seconds to a schedule. Far more means the host itself stopped.
SCHEDULE_OVERRUN_SECONDS = 60


def overran(manifest: dict[str, Any]) -> bool:
    scheduled = manifest.get("parameters", {}).get("fault_seconds")
    actual = manifest.get("timings", {}).get("fault_duration_seconds")
    return bool(scheduled and actual and actual > scheduled + SCHEDULE_OVERRUN_SECONDS)


def compact(directory: Path) -> dict[str, Any]:
    manifest = json.loads((directory / "manifest.json").read_text())
    if manifest["result"] not in ("passed", "finding") or overran(manifest):
        # An attempt without a valid verdict stays visible but carries no measurements.
        return {
            key: manifest.get(key) for key in ("run_id", "scenario", "seed", "result", "cleanup")
        } | {
            "phase": manifest.get("phase"),
            "error": manifest.get("error"),
            "verdict_valid": False,
            "fault_duration_seconds": manifest.get("timings", {}).get("fault_duration_seconds"),
        }
    row = {key: manifest[key] for key in COPIED if key in manifest} | {"verdict_valid": True}
    audit = manifest.get("audit", {})
    ledger = manifest.get("ledger_summary", {})
    row["image_ids"] = {
        name: value["image"]
        for name, value in manifest.get("containers", {}).items()
        if name in ("ingest", "api", "worker", "clickhouse", "postgres", "s3")
    }
    row["statuses"] = ledger.get("statuses")
    row["status_violations"] = ledger.get("contract_violations", [])
    row["audit"] = {key: audit.get(key) for key in AUDIT_FIELDS}
    row["drill"] = manifest.get("drill", {})
    canaries = directory / "canaries.jsonl"
    rows = (
        [json.loads(line) for line in canaries.read_text().splitlines()]
        if canaries.exists()
        else []
    )
    row["canary_violations"] = [item for item in rows if not item.get("contract_ok", True)]
    row["evidence_sha256"] = {
        name: hashlib.sha256((directory / name).read_bytes()).hexdigest()
        for name in EVIDENCE
        if (directory / name).exists()
    }
    return row


def export(root: Path, output: Path) -> list[dict[str, Any]]:
    rows = [
        compact(path.parent)
        for path in sorted(root.glob("*/manifest.json"))
        if path.parent.name >= FIRST_CATALOG_RUN
    ]
    output.write_text("".join(json.dumps(row, separators=(",", ":")) + "\n" for row in rows))
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT / "target/robustness")
    parser.add_argument("--output", type=Path, default=ROOT / "docs/robustness-results.jsonl")
    args = parser.parse_args()
    print(f"exported {len(export(args.root, args.output))} runs")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
