"""Registry imports and coverage must not turn catalog promises into evidence."""

from __future__ import annotations

import copy
import importlib
import json
import sys
from collections import Counter
from pathlib import Path
from typing import Any

import pytest

# Tools are stdlib scripts, not installed worker/runtime dependencies.
PYTHON = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PYTHON))
importer = importlib.import_module("tools.registry.importer")
model = importlib.import_module("tools.registry.model")
matrix = importlib.import_module("tools.registry.matrix")
cli = importlib.import_module("tools.registry.__main__")
REPO = PYTHON.parent


def registry() -> dict[str, Any]:
    criterion = {"id": "ING-001", "priority": "P0", "layer": ["BB"], "oracle": ["SPEC"]}
    src = importer.source("AC", "ING-001", 1, "1. Ingest", "Only valid bodies are accepted")
    candidate = importer.candidate(src, criterion_ids=["ING-001"], areas=["ING"])
    return importer.deduplicate([criterion], [candidate], {})  # type: ignore[no-any-return]


def result(data: dict[str, Any], polarity: str = "positive", **extra: Any) -> dict[str, Any]:
    return {
        "row_id": data["rows"][0]["id"],
        "test": "test_ingest",
        "criterion_ids": ["ING-001"],
        "layer": "BB",
        "polarity": polarity,
        "oracle": "SPEC",
        "provenance": "spec-design",
        "result": "passed",
        **extra,
    }


def test_table_parser_preserves_code_and_escaped_pipes() -> None:
    assert importer.cells(r"| ING-001 | `a|b` and a\|b and ``x`|y`` | P0 |") == [
        "ING-001",
        "`a|b` and a|b and ``x`|y``",
        "P0",
    ]
    with pytest.raises(ValueError, match="table has"):
        importer.tables("| A | B |\n| --- | --- |\n| x | y | z |")


def test_criterion_shorthand_expands_every_member() -> None:
    assert importer.criterion_refs("ING-001/005/006, CST-006..008/017, EXP-001..EXP-003") == [
        "CST-006",
        "CST-007",
        "CST-008",
        "CST-017",
        "EXP-001",
        "EXP-002",
        "EXP-003",
        "ING-001",
        "ING-005",
        "ING-006",
    ]
    with pytest.raises(ValueError, match="descending"):
        importer.criterion_refs("ING-003..001")


def test_security_prose_cases_keep_continuations_and_skip_metadata() -> None:
    text = """## 3. Authentication
### 3.1 API keys
- **T** auth.rs
- **I / cases:**
  1. wrong key is refused
     before any read
  2. expired key is refused
- **M:** CWE-287
### 4.2 Addresses
- **DNS rebinding:** resolves once
  and connects to that address
- **S:** Critical
"""
    cases = importer.security_cases(text)
    assert [c["source"]["id"] for c in cases] == ["SEC:3.1-01", "SEC:3.1-02", "SEC:4.2-01"]
    assert "before any read" in cases[0]["source"]["description"]
    assert "connects to that address" in cases[2]["source"]["description"]


def test_imports_all_catalog_types_and_excludes_void_cloud_parity(tmp_path: Path) -> None:
    texts = {
        "AC": """## 1. Ingest
| ID | Statement | Src | Pri | Verify | Cov |
| --- | --- | --- | --- | --- | --- |
| ING-001 | body roundtrip | LC | P0 | I+BB: SDK | C misleading-name |
""",
        "IO": """### 2.3 Chains
1. **Trace then score.** Read the feedback.
## 3. Model
### 8.1 Tracing
| Id | Input | Path highlights | Lane |
| --- | --- | --- | --- |
| LS-09-W | late patch | resolved | N |
""",
        "SC": """### 2.1 Scenarios
| ID | Intent | Setup | Input | Expected observable outputs | AC | LLM · when · tier |
| --- | --- | --- | --- | --- | --- | --- |
| LSI-01 | tree | SDK | run | same data | ING-001 | 0 · now · PR |
### JRN-1: journey
A checkpoint.
""",
        "SEC": "### 3.1 Keys\n- **I / cases:**\n  1. expired means 401\n",
        "RB": """### 4.3 Chaos
| Id | Fault | Expected | Recovery and audit |
| --- | --- | --- | --- |
| C-S3-01 | blob down | no ack | recover |
### 7.2 Cloud parity
| Id | Script | Compared read-backs |
| --- | --- | --- |
| P-01 | real LangSmith | same |
""",
    }
    for key, filename in importer.FILES.items():
        (tmp_path / filename).write_text(texts[key])
    criteria, candidates = importer.import_catalogs(tmp_path)
    assert len(criteria) == 1
    assert criteria[0]["layer"] == ["BB", "I"]
    by_id = {c["source"]["id"]: c for c in candidates}
    assert set(by_id) == {
        "AC:ING-001",
        "IO:CH-01",
        "IO:LS-09-W",
        "SC:LSI-01",
        "SC:JRN-1",
        "SEC:3.1-01",
        "RB:C-S3-01",
        "RB:P-01",
    }
    assert by_id["RB:P-01"]["status"] == "excluded"
    assert by_id["SC:LSI-01"]["criterion_ids"] == ["ING-001"]
    assert "Cov" not in by_id["AC:ING-001"]["source"]["fields"]


def test_dedup_preserves_sources_and_never_reuses_retired_ids() -> None:
    src1 = importer.source("IO", "LS-01", 1, "8.1", "same behaviour")
    src2 = importer.source("SC", "LSI-01", 2, "2.1", "same behaviour")
    a, b = importer.candidate(src1, areas=["ING"]), importer.candidate(src2, areas=["ING"])
    data = importer.deduplicate([], [a, b], {})
    assert len(data["rows"]) == 1
    assert len(data["rows"][0]["sources"]) == 2
    assert importer.deduplicate([], [b, a], {}, data) == data
    empty = importer.deduplicate([], [], {}, data)
    fresh = importer.deduplicate([], [a], {}, empty)
    assert fresh["rows"][0]["id"] != data["rows"][0]["id"]
    # A different oracle is meaningful, even when the words are identical.
    different = importer.deduplicate([], [a, {**b, "oracle": ["MODEL"]}], {})
    assert len(different["rows"]) == 2


def test_explicit_equivalence_unifies_oracles_without_losing_original_inputs() -> None:
    candidates = [
        importer.candidate(importer.source("IO", "LS-01", 1, "8.1", "Py tree"), areas=["ING"]),
        importer.candidate(importer.source("SC", "LSI-01", 2, "2.1", "JS tree"), areas=["ING"]),
    ]
    group = {
        "key": "nested-tree",
        "sources": ["IO:LS-01", "SC:LSI-01"],
        "kind": "behaviour",
        "oracle": ["MODEL", "SDK"],
        "provenance": ["model", "sdk"],
    }
    data = importer.deduplicate([], candidates, {"groups": [group]})
    assert len(data["rows"]) == 1
    assert {s["description"] for s in data["rows"][0]["sources"]} == {"Py tree", "JS tree"}
    with pytest.raises(ValueError, match="multiply grouped"):
        importer.deduplicate([], candidates, {"groups": [group, group]})


def test_planned_or_establishes_rows_cannot_claim_coverage() -> None:
    for status in ["planned", "establishes", "excluded", "blocked:D1"]:
        data = registry()
        data["rows"][0]["status"] = status
        report = matrix.build_matrix(data, [result(data), result(data, "negative")])
        assert report["uncovered"] == {"P0": ["ING-001"], "P1": []}


def test_coverage_requires_both_polarities_at_required_layer() -> None:
    data = registry()
    data["rows"][0].update(status="active", owner="test_ingest")
    positive, negative = result(data), result(data, "negative")
    assert matrix.build_matrix(data, [positive])["uncovered"]["P0"] == ["ING-001"]
    for changes in [
        {"layer": "U"},
        {"result": "skipped"},
        {"result": "xfail"},
        {"result": "failed"},
        {"provenance": "spec-as-implemented"},
    ]:
        assert matrix.build_matrix(data, [positive, {**negative, **changes}])["uncovered"]["P0"]
    assert matrix.build_matrix(data, [positive, negative])["uncovered"]["P0"] == []
    with pytest.raises(ValueError, match="no passing owner"):
        matrix.build_matrix(data, [])


def test_p0_reference_oracle_requires_an_independent_expectation() -> None:
    data = registry()
    data["criteria"][0]["oracle"] = ["REF"]
    row = data["rows"][0]
    row.update(status="active", owner="test_ingest", oracle=["REF", "SPEC"])
    row["signature"] = model.signature(row["dimensions"], row["oracle"])
    tests = [
        result(data, polarity, oracle="REF", provenance="ref")
        for polarity in ["positive", "negative"]
    ]
    report = matrix.build_matrix(data, tests)
    assert report["criteria"][0]["independent_oracle_missing"]
    tests.append(result(data, test="independent_spec", oracle="SPEC", provenance="spec-design"))
    assert matrix.build_matrix(data, tests)["uncovered"]["P0"] == []


@pytest.mark.parametrize("kind", ["volume", "conformance"])
def test_volume_and_conformance_do_not_count_as_behaviour(kind: str) -> None:
    data = registry()
    row = data["rows"][0]
    prefix = "VOL" if kind == "volume" else "CNF"
    row.update(id=f"{prefix}-0001", kind=kind, status="active", owner="test_ingest")
    row["dimensions"]["evidence_kind"] = kind
    row["signature"] = model.signature(row["dimensions"], row["oracle"])
    data["next_ids"][prefix] = 2
    report = matrix.build_matrix(data, [result(data), result(data, "negative")])
    assert report["counts"]["distinct_behaviours"] == 0
    assert report["uncovered"]["P0"] == ["ING-001"]


def test_invalid_rows_and_unknown_evidence_fail_closed() -> None:
    data = registry()
    duplicate = copy.deepcopy(data["rows"][0])
    duplicate["id"] = "BHV-0002"
    data["next_ids"]["BHV"] = 3
    data["rows"].append(duplicate)
    with pytest.raises(ValueError, match="duplicate signature"):
        model.validate(data)
    data = registry()
    with pytest.raises(ValueError, match="unknown evidence row"):
        matrix.build_matrix(data, [result(data, row_id="BHV-9999")])
    with pytest.raises(ValueError, match="unknown or unlinked"):
        matrix.build_matrix(data, [result(data, criterion_ids=["ING-999"])])
    data["rows"][0]["signature"] = "wrong"
    with pytest.raises(ValueError, match="signature does not match"):
        model.validate(data)


def test_active_chaos_needs_a_numeric_recovery_deadline() -> None:
    data = registry()
    row = data["rows"][0]
    row.update(status="active", owner="test_ingest")
    row["sources"][0]["id"] = "RB:C-S3-01"
    for deadline in [None, 0, -1, "soon", True, float("inf")]:
        row["recovery_deadline_s"] = deadline
        with pytest.raises(ValueError, match="recovery_deadline"):
            model.validate(data)
    row["recovery_deadline_s"] = 30
    model.validate(data)


def test_checked_in_catalog_completeness_and_offline_report(tmp_path: Path) -> None:
    data = model.read_json(REPO / "tests/registry/behaviours.json")
    model.validate(data)
    assert Counter(c["priority"] for c in data["criteria"]) == {"P0": 408, "P1": 289, "P2": 34}
    sources = [s for row in data["rows"] for s in row["sources"]]
    assert Counter(s["id"].split(":")[0] for s in sources) == {
        "AC": 753,
        "IO": 184,
        "SC": 342,
        "SEC": 78,
        "RB": 169,
    }
    assert sum(s["id"].startswith("RB:C-") for s in sources) == 63
    assert sum(s["id"].startswith("SC:CX-") for s in sources) == 7
    excluded = [row for row in data["rows"] if row["status"] == "excluded"]
    assert len(excluded) == 14
    assert all(row["sources"][0]["id"].startswith("RB:P-") for row in excluded)
    # CI needs only committed rows, not the private source directory or a database.
    assert cli.main(["report", "--output", str(tmp_path)]) == 0
    report = json.loads((tmp_path / "matrix.json").read_text())
    assert report["counts"]["distinct_behaviours"] == 1318
    assert len(report["uncovered"]["P0"]) == 408
    assert len(report["uncovered"]["P1"]) == 289
    assert report["counts"]["passing_behaviours"] == 0
    assert (tmp_path / "summary.md").is_file()
    before = (tmp_path / "matrix.json").read_bytes()
    assert cli.main(["report", "--output", str(tmp_path)]) == 0
    assert (tmp_path / "matrix.json").read_bytes() == before


def test_cli_rejects_duplicate_json_keys_and_does_not_write_partial_report(tmp_path: Path) -> None:
    path = tmp_path / "bad.json"
    path.write_text('{"schema_version": 1, "schema_version": 2}')
    output = tmp_path / "output"
    assert cli.main(["report", "--registry", str(path), "--output", str(output)]) == 1
    assert not output.exists()
