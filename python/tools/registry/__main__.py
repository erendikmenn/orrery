"""Run with `uv run --directory python python -m tools.registry --help`."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from .importer import deduplicate, import_catalogs
from .matrix import build_matrix, markdown
from .model import read_json, write_json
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
        "--evidence", type=Path, help="explicit test results; absent means no coverage"
    )
    report.add_argument("--output", type=Path, default=REPO / "target/registry")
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
            write_json(args.output / "matrix.json", matrix)
            (args.output / "summary.md").write_text(markdown(matrix))
            print(
                f"Registry: {matrix['counts']['distinct_behaviours']} distinct behaviours; "
                f"uncovered P0={len(matrix['uncovered']['P0'])}, "
                f"P1={len(matrix['uncovered']['P1'])}."
            )
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"registry: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
