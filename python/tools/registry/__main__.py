"""Run with `uv run --directory python python -m tools.registry --help`."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from .discovery import verify_discovery
from .existing import coverage, read_existing
from .families import validate_families
from .importer import deduplicate, import_catalogs
from .matrix import build_matrix, markdown
from .model import read_json, write_json
from .scenarios import read_scenarios
from .scenarios import summary as scenario_summary
from .storage import read_dedup, read_registry, write_registry
from .time_sources import validate_time_sources

REPO = Path(__file__).resolve().parents[3]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    ingest = sub.add_parser("import", help="derive committed rows from the five campaign catalogs")
    ingest.add_argument("--catalog-dir", type=Path, required=True)
    ingest.add_argument(
        "--dedup",
        type=Path,
        default=REPO / "tests/registry/dedup",
        help="dedup JSON Lines directory",
    )
    ingest.add_argument(
        "--registry",
        type=Path,
        default=REPO / "tests/registry",
        help="registry JSON Lines directory",
    )
    report = sub.add_parser(
        "report", help="validate committed rows and generate coverage artifacts"
    )
    report.add_argument(
        "--registry",
        type=Path,
        default=REPO / "tests/registry",
        help="registry JSON Lines directory",
    )
    report.add_argument(
        "--evidence",
        type=Path,
        help="explicit campaign results; separate from existing assertion presence",
    )
    report.add_argument("--output", type=Path, default=REPO / "target/registry")
    audit = sub.add_parser("verify-discovery", help="compare fresh runner lists to reviewed tests")
    audit.add_argument("--registry", type=Path, default=REPO / "tests/registry")
    for runner in ("cargo", "pytest", "node", "vitest"):
        audit.add_argument(f"--{runner}-list", type=Path, required=True)
    audit.add_argument(
        "--target-os", help="the OS the lists come from, as Rust names it; default this machine"
    )
    args = parser.parse_args(argv)
    try:
        if args.command == "import":
            criteria, candidates = import_catalogs(args.catalog_dir)
            previous = read_registry(args.registry) if args.registry.exists() else None
            if previous is not None and any(
                r["owner"] or r["status"] == "active" for r in previous["rows"]
            ):
                raise ValueError(
                    "refusing to overwrite owned rows; import to a new path and review"
                )
            data = deduplicate(criteria, candidates, read_dedup(args.dedup), previous)
            write_registry(args.registry, data)
            print(
                f"Imported {len(candidates)} sources and {len(criteria)} criteria "
                f"into {len(data['rows'])} rows."
            )
        elif args.command == "verify-discovery":
            data = read_registry(args.registry)
            records = read_existing(
                args.registry / "existing-tests", {c["id"] for c in data["criteria"]}, REPO
            )
            counts = verify_discovery(
                records,
                {
                    runner: getattr(args, f"{runner}_list")
                    for runner in ("cargo", "pytest", "node", "vitest")
                },
                REPO,
                args.target_os,
            )
            print(
                "Discovery matches reviewed tests: "
                + ", ".join(f"{runner}={count}" for runner, count in counts.items())
            )
        else:
            evidence = read_json(args.evidence) if args.evidence else []
            if not isinstance(evidence, list):
                raise ValueError("evidence must be an array")
            data = read_registry(args.registry)
            matrix = build_matrix(data, evidence)
            time_path = args.registry / "time-sources.toml"
            if time_path.exists():
                matrix["time_sources"] = validate_time_sources(
                    time_path, {c["id"] for c in data["criteria"]}, REPO
                )
            existing_path = args.registry / "existing-tests"
            if existing_path.exists():
                records = read_existing(existing_path, {c["id"] for c in data["criteria"]}, REPO)
                matrix["existing_coverage"] = coverage(data["criteria"], records)
                scenarios = args.registry / "scenarios.jsonl"
                known = {record["id"] for record in records}
                if scenarios.exists():
                    matrix["named_scenarios"] = scenario_summary(
                        read_scenarios(scenarios, data["rows"], known)
                    )
                families = args.registry / "families"
                if families.exists():
                    matrix["families"] = validate_families(families, known, REPO)
            write_json(args.output / "matrix.json", matrix)
            (args.output / "summary.md").write_text(markdown(matrix))
            print(
                f"Registry: {matrix['counts']['distinct_behaviours']} distinct behaviours; "
                f"campaign gate missing P0={len(matrix['uncovered']['P0'])}, "
                f"P1={len(matrix['uncovered']['P1'])}."
            )
            if "named_scenarios" in matrix:
                named = matrix["named_scenarios"]
                print(
                    f"Named scenarios: {named['total']}; exercised={named['exercised']}, "
                    f"partly={named['partly']}, not exercised={named['not_exercised']}."
                )
            if "existing_coverage" in matrix:
                for priority in ("P0", "P1"):
                    counts = matrix["existing_coverage"]["priorities"][priority]
                    print(
                        f"Existing {priority}: positive only={counts['positive_only']}, "
                        f"negative only={counts['negative_only']}, both={counts['both']}, "
                        f"none={counts['none']}."
                    )
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"registry: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
