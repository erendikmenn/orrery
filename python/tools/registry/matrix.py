"""Coverage from explicit result evidence; catalog promises never count as tests."""

from __future__ import annotations

from collections import Counter
from typing import Any

from .existing import markdown as existing_markdown
from .families import markdown as family_markdown
from .model import LAYERS, ORACLES, PROVENANCE, VERSION, strings, validate
from .scenarios import markdown as scenario_markdown


def layer_matches(required: str, observed: str) -> bool:
    # No guessed hierarchy: U cannot satisfy BB, and I cannot satisfy E2E.
    return observed == required or (required == "E2E" and observed in {"E2E-PY", "E2E-JS"})


def build_matrix(data: dict[str, Any], evidence: list[dict[str, Any]]) -> dict[str, Any]:
    validate(data)
    rows = {row["id"]: row for row in data["rows"]}
    criteria = {c["id"]: c for c in data["criteria"]}
    seen: set[tuple[str, str, str, str]] = set()
    for result in evidence:
        if not isinstance(result, dict) or any(
            not isinstance(result.get(key), str) or not result[key]
            for key in ("row_id", "test", "layer", "polarity", "oracle", "provenance", "result")
        ):
            raise ValueError("malformed evidence record")
        row = rows.get(result["row_id"])
        if row is None:
            raise ValueError(f"unknown evidence row: {result['row_id']}")
        strings(result.get("criterion_ids"), "evidence.criterion_ids", empty=True)
        if not set(result["criterion_ids"]) <= set(row["criterion_ids"]):
            raise ValueError("evidence names an unknown or unlinked criterion")
        if result["layer"] not in LAYERS or result["oracle"] not in ORACLES:
            raise ValueError("unknown evidence layer or oracle")
        if result["oracle"] not in row["oracle"]:
            raise ValueError("evidence oracle is not declared by its row")
        if result["polarity"] not in {"positive", "negative"}:
            raise ValueError("evidence polarity must be positive or negative")
        if result["result"] not in {"passed", "failed", "skipped", "xfail", "error"}:
            raise ValueError("unknown evidence result")
        if result["provenance"] not in PROVENANCE and not result["provenance"].startswith(
            "external:"
        ):
            raise ValueError("unknown evidence provenance")
        key = (result["row_id"], result["test"], result["layer"], result["polarity"])
        if key in seen:
            raise ValueError("duplicate evidence result")
        seen.add(key)
    for row in rows.values():
        if row["status"] == "active" and not any(
            e["row_id"] == row["id"] and e["test"] == row["owner"] and e["result"] == "passed"
            for e in evidence
        ):
            raise ValueError(f"active row {row['id']} has no passing owner test")
    matrix = []
    uncovered: dict[str, list[str]] = {"P0": [], "P1": []}
    as_implemented = []
    for cid, criterion in sorted(criteria.items()):
        linked = [r for r in rows.values() if cid in r["criterion_ids"]]
        tests = sorted(
            [e for e in evidence if cid in e["criterion_ids"]],
            key=lambda e: (e["test"], e["layer"], e["polarity"]),
        )
        eligible = [
            e
            for e in tests
            if e["result"] == "passed"
            and rows[e["row_id"]]["kind"] == "behaviour"
            and rows[e["row_id"]]["status"] == "active"
            and e["provenance"] not in {"unknown", "spec-as-implemented"}
        ]
        missing = [
            {"layer": layer, "polarity": polarity}
            for layer in criterion["layer"]
            for polarity in ("positive", "negative")
            if not any(
                layer_matches(layer, e["layer"]) and e["polarity"] == polarity for e in eligible
            )
        ]
        independent_needed = (
            criterion["priority"] == "P0"
            and "REF" in criterion["oracle"]
            and cid.split("-")[0] in {"MRG", "ING", "OTLP", "QRY"}
        )
        independent = any(
            e["provenance"] in {"model", "spec-design", "sdk", "calc"}
            or e["provenance"].startswith("external:")
            for e in eligible
            if any(layer_matches(layer, e["layer"]) for layer in criterion["layer"])
        )
        covered = not missing and (not independent_needed or independent)
        if criterion["priority"] in uncovered and not covered:
            uncovered[criterion["priority"]].append(cid)
        provenances = {p for r in linked for p in r["provenance"]}
        if provenances == {"spec-as-implemented"}:
            as_implemented.append(cid)
        matrix.append(
            {
                "criterion_id": cid,
                "priority": criterion["priority"],
                "required_layers": criterion["layer"],
                "row_ids": [r["id"] for r in linked],
                "tests": tests,
                "covered": covered,
                "missing": missing,
                "independent_oracle_missing": independent_needed and not independent,
            }
        )
    included = [r for r in rows.values() if r["status"] != "excluded"]
    area_counts: dict[str, dict[str, int]] = {}
    for area in sorted({a for r in included for a in r["areas"]}):
        area_counts[area] = dict(
            sorted(Counter(r["kind"] for r in included if area in r["areas"]).items())
        )
    return {
        "schema_version": VERSION,
        "criteria": matrix,
        "counts": {
            "criteria": len(criteria),
            "source_rows": sum(len(r["sources"]) for r in rows.values()),
            "registry_rows": len(rows),
            "distinct_behaviours": sum(r["kind"] == "behaviour" for r in included),
            "conformance": sum(r["kind"] == "conformance" for r in included),
            "volume": sum(r["kind"] == "volume" for r in included),
            "excluded": len(rows) - len(included),
            "establishes": sum(r["status"] == "establishes" for r in included),
            "passing_behaviours": len(
                {
                    e["row_id"]
                    for e in evidence
                    if e["result"] == "passed"
                    and rows[e["row_id"]]["kind"] == "behaviour"
                    and rows[e["row_id"]]["status"] == "active"
                }
            ),
        },
        "counts_per_area": area_counts,
        "uncovered": uncovered,
        "only_as_implemented_oracle": as_implemented,
        "unmapped_sources": sorted(
            s["id"] for r in included if not r["criterion_ids"] for s in r["sources"]
        ),
        "diversity": {
            "dimension_pair_coverage": None,
            "reason": "Catalog import is not executed dimension evidence.",
        },
    }


def markdown(matrix: dict[str, Any]) -> str:
    counts = matrix["counts"]
    lines = [
        "# Campaign registry",
        "",
        f"{counts['source_rows']} source rows → {counts['registry_rows']} registry rows.",
        f"Distinct planned behaviours: **{counts['distinct_behaviours']}**; "
        f"passing behaviours: **{counts['passing_behaviours']}**.",
        f"Conformance: {counts['conformance']}; volume: {counts['volume']}; "
        f"excluded: {counts['excluded']}; establishes: {counts['establishes']}.",
        "",
        "Counts measure signatures, not completed tests. "
        "Area totals overlap for shared behaviours.",
        "",
        "| Area | Behaviour | Conformance | Volume |",
        "| --- | ---: | ---: | ---: |",
    ]
    for area, values in matrix["counts_per_area"].items():
        lines.append(
            f"| {area} | {values.get('behaviour', 0)} | "
            f"{values.get('conformance', 0)} | {values.get('volume', 0)} |"
        )
    if "existing_coverage" in matrix:
        lines.extend(["", *existing_markdown(matrix["existing_coverage"])])
    if "named_scenarios" in matrix:
        lines.extend(["", *scenario_markdown(matrix["named_scenarios"])])
    if "families" in matrix:
        lines.extend(["", *family_markdown(matrix["families"])])
    lines.extend(["", "## Campaign acceptance gate (execution evidence)", ""])
    for priority, ids in matrix["uncovered"].items():
        lines.append(
            f"- {priority}: **{len(ids)}** "
            "(full ids and missing layer/polarity evidence in `matrix.json`)."
        )
    lines.extend(
        [
            "- Criteria with only an as-implemented oracle: "
            f"{len(matrix['only_as_implemented_oracle'])}.",
            f"- Sources awaiting a precise criterion mapping: {len(matrix['unmapped_sources'])}.",
            "- X16 dimension-pair coverage: unmeasured; "
            "imported descriptions are not passing executions.",
            "",
        ]
    )
    if "time_sources" in matrix:
        time = matrix["time_sources"]
        lines.extend(
            [
                "## Time sources",
                "",
                f"{time['sites']} validated source anchors across {time['files']} product files.",
                "Dependencies and current test controls are in `matrix.json` and "
                "`tests/registry/time-sources.toml`; these are not coverage evidence.",
                "",
            ]
        )
    return "\n".join(lines)
