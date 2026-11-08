"""Registry imports and coverage must not turn catalog promises into evidence."""

from __future__ import annotations

import copy
import hashlib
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
storage = importlib.import_module("tools.registry.storage")
matrix = importlib.import_module("tools.registry.matrix")
cli = importlib.import_module("tools.registry.__main__")
families = importlib.import_module("tools.registry.families")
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
    data = storage.read_registry(REPO / "tests/registry")
    model.validate(data)
    assert Counter(c["priority"] for c in data["criteria"]) == {"P0": 414, "P1": 294, "P2": 34}
    sources = [s for row in data["rows"] for s in row["sources"]]
    assert Counter(s["id"].split(":")[0] for s in sources) == {
        "AC": 764,
        "DEC": 1,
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
    assert report["counts"] == {
        "criteria": 742,
        "source_rows": 1538,
        "registry_rows": 1494,
        "distinct_behaviours": 1330,
        "conformance": 110,
        "volume": 40,
        "excluded": 14,
        "establishes": 23,
        "passing_behaviours": 0,
    }
    assert len(report["uncovered"]["P0"]) == 414
    assert len(report["uncovered"]["P1"]) == 294
    assert report["counts"]["passing_behaviours"] == 0
    assert (tmp_path / "summary.md").is_file()
    before = (tmp_path / "matrix.json").read_bytes()
    assert cli.main(["report", "--output", str(tmp_path)]) == 0
    assert (tmp_path / "matrix.json").read_bytes() == before


def test_cli_rejects_duplicate_json_keys_and_does_not_write_partial_report(tmp_path: Path) -> None:
    path = tmp_path / "bad"
    path.mkdir()
    (path / "meta.json").write_text('{"schema_version": 1, "schema_version": 2}')
    output = tmp_path / "output"
    assert cli.main(["report", "--registry", str(path), "--output", str(output)]) == 1
    assert not output.exists()


def test_jsonl_roundtrip_and_single_owner_edit_changes_one_line(tmp_path: Path) -> None:
    data = storage.read_registry(REPO / "tests/registry")
    storage.write_registry(tmp_path, data)
    assert storage.read_registry(tmp_path) == data
    filenames = ["meta.json", "criteria.jsonl", *storage.FAMILY_FILES.values()]
    before = {name: (tmp_path / name).read_bytes() for name in filenames}
    data["rows"][0]["owner"] = "tests/test_trace.py::test_roundtrip"
    storage.write_registry(tmp_path, data)
    after = {name: (tmp_path / name).read_bytes() for name in filenames}
    assert [name for name in filenames if before[name] != after[name]] == ["behaviour.jsonl"]
    lines_before = before["behaviour.jsonl"].split(b"\n")
    lines_after = after["behaviour.jsonl"].split(b"\n")
    assert len(lines_before) == len(lines_after)
    assert sum(a != b for a, b in zip(lines_before, lines_after, strict=True)) == 1
    assert storage.read_registry(tmp_path) == data


@pytest.mark.parametrize(
    ("contents", "message"),
    [
        ('{"id":"B"}\n{"id":"A"}\n', "unique and sorted"),
        ('{"id":"A"}\n{"id":"A"}\n', "unique and sorted"),
        ('{"id":"A","id":"B"}\n', "duplicate JSON key"),
        ('{"id":"A"}\n\n', "records.jsonl:2"),
        ('{\n"id":"A"\n}\n', "records.jsonl:1"),
        ("[]\n", "object with a string id"),
        ('{"id":"A"} {"id":"B"}\n', "Extra data"),
    ],
)
def test_jsonl_rejects_invalid_records(tmp_path: Path, contents: str, message: str) -> None:
    path = tmp_path / "records.jsonl"
    path.write_text(contents)
    with pytest.raises(ValueError, match=message):
        storage.read_records(path)


def test_jsonl_keeps_embedded_newlines_and_unicode_on_one_physical_line(tmp_path: Path) -> None:
    records = [{"id": "B", "description": "line one\nline two\r\nTürkçe\u2028text"}, {"id": "A"}]
    path = tmp_path / "records.jsonl"
    storage.write_records(path, records)
    assert path.read_bytes().count(b"\n") == 2
    assert storage.read_records(path) == list(reversed(records))


def test_registry_rejects_missing_or_misfiled_family_and_embedded_collections(
    tmp_path: Path,
) -> None:
    data = registry()
    storage.write_registry(tmp_path, data)
    (tmp_path / "volume.jsonl").unlink()
    with pytest.raises(FileNotFoundError):
        storage.read_registry(tmp_path)
    storage.write_registry(tmp_path, data)
    (tmp_path / "volume.jsonl").write_bytes((tmp_path / "behaviour.jsonl").read_bytes())
    with pytest.raises(ValueError, match="kind does not match"):
        storage.read_registry(tmp_path)
    storage.write_registry(tmp_path, data)
    meta = model.read_json(tmp_path / "meta.json")
    model.write_json(tmp_path / "meta.json", {**meta, "rows": []})
    with pytest.raises(ValueError, match="must not embed"):
        storage.read_registry(tmp_path)


def test_split_dedup_roundtrip_and_deterministic_serialization(tmp_path: Path) -> None:
    data = storage.read_dedup(REPO / "tests/registry/dedup")
    storage.write_dedup(tmp_path, data)
    assert storage.read_dedup(tmp_path) == data
    assert len(data["groups"]) == 28
    assert len(data["amendments"]) == 14
    before = {p.name: p.read_bytes() for p in tmp_path.iterdir()}
    data["groups"].reverse()
    storage.write_dedup(tmp_path, data)
    assert {p.name: p.read_bytes() for p in tmp_path.iterdir()} == before
    groups = storage.read_records(tmp_path / "groups.jsonl")
    groups[0]["key"] = "conflicting-key"
    storage.write_records(tmp_path / "groups.jsonl", groups)
    with pytest.raises(ValueError, match="not a second key"):
        storage.read_dedup(tmp_path)


def test_import_cli_writes_directory_and_preserves_owned_row_guard(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    data = registry()
    src = importer.source("AC", "ING-001", 1, "1. Ingest", "Only valid bodies are accepted")
    candidate = importer.candidate(src, criterion_ids=["ING-001"], areas=["ING"])

    def catalogs(_path: Path) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
        return copy.deepcopy(data["criteria"]), [copy.deepcopy(candidate)]

    monkeypatch.setattr(cli, "import_catalogs", catalogs)
    config = tmp_path / "dedup"
    storage.write_dedup(config, {"schema_version": 1, "groups": [], "amendments": {}})
    directory = tmp_path / "registry"
    args = [
        "import",
        "--catalog-dir",
        str(tmp_path),
        "--dedup",
        str(config),
        "--registry",
        str(directory),
    ]
    assert cli.main(args) == 0
    assert storage.read_registry(directory) == data
    before = {p.name: p.read_bytes() for p in directory.iterdir()}
    assert cli.main(args) == 0
    assert {p.name: p.read_bytes() for p in directory.iterdir()} == before
    data["rows"][0]["owner"] = "test_ingest"
    storage.write_registry(directory, data)
    assert cli.main(args) == 1
    assert storage.read_registry(directory) == data


def test_security_files_are_inside_the_file_inventory_and_the_discovery_filter(
    tmp_path: Path,
) -> None:
    existing = importlib.import_module("tools.registry.existing")
    discovery = importlib.import_module("tools.registry.discovery")
    security = tmp_path / "python/security"
    security.mkdir(parents=True)
    (security / "test_cases.py").write_text("def test_case():\n    pass\n")
    (security / "test_nothing.py").write_text("VALUE = 1\n")
    (security / "helpers.py").write_text("def test_like_helper():\n    pass\n")
    assert existing.test_source_files(tmp_path) == {"python/security/test_cases.py"}

    name = "security/test_cases.py::test_case"
    snapshots = {runner: tmp_path / runner for runner in ("cargo", "pytest", "node", "vitest")}
    snapshots["cargo"].write_text("")
    snapshots["node"].write_text("")
    snapshots["vitest"].write_text("[]")
    snapshots["pytest"].write_text(f"{name}\n")
    record = {"runner": "pytest", "id": f"pytest:{name}", "name": name}
    assert discovery.verify_discovery([record], snapshots, tmp_path)["pytest"] == 1
    with pytest.raises(ValueError, match="pytest discovery differs"):
        discovery.verify_discovery([], snapshots, tmp_path)


def test_a_test_compiled_for_one_os_is_expected_on_that_os_only(tmp_path: Path) -> None:
    discovery = importlib.import_module("tools.registry.discovery")
    name = "only_here"
    snapshots = {runner: tmp_path / runner for runner in ("cargo", "pytest", "node", "vitest")}
    for runner in ("pytest", "node"):
        snapshots[runner].write_text("")
    snapshots["vitest"].write_text("[]")
    listed = f"     Running tests/limits.rs (target/debug/deps/limits-0)\n{name}: test\n"
    record = {
        "runner": "cargo",
        "id": f"rust:orrery-server:limits::{name}",
        "name": name,
        "target_os": "linux",
    }
    unit = "     Running unittests src/lib.rs (target/debug/deps/orrery_server-0)\n"
    snapshots["cargo"].write_text(unit + listed)
    assert discovery.verify_discovery([record], snapshots, tmp_path, "linux")["cargo"] == 1
    with pytest.raises(ValueError, match=f"unreviewed=.*{name}"):
        discovery.verify_discovery([record], snapshots, tmp_path, "macos")
    snapshots["cargo"].write_text(unit)
    assert discovery.verify_discovery([record], snapshots, tmp_path, "macos")["cargo"] == 0
    with pytest.raises(ValueError, match=f"missing=.*{name}"):
        discovery.verify_discovery([record], snapshots, tmp_path, "linux")


@pytest.mark.parametrize(
    ("attributes", "expected"),
    [
        ('#[tokio::test]\n#[cfg(target_os = "linux")] // why\n#[ignore = "x"]\n', "linux"),
        ('#[cfg(target_os = "macos")]\n#[test]\n', "macos"),
        ("#[tokio::test]\n", None),
        ('#[cfg(target_os = "linux")]\nfn other() {}\n\n#[test]\n', None),
        ("#[cfg(unix)]\n#[test]\n", None),
    ],
    ids=["after-test", "before-test", "no-cfg", "another-function", "family"],
)
def test_the_platform_of_a_rust_test_is_read_from_its_own_attributes(
    attributes: str, expected: str | None
) -> None:
    existing = importlib.import_module("tools.registry.existing")
    lines = f"{attributes}async fn case() {{}}\n".splitlines()
    assert existing.rust_target_os(lines, "case") == expected


def test_the_registry_refuses_a_platform_the_source_does_not_state(tmp_path: Path) -> None:
    existing = importlib.import_module("tools.registry.existing")
    source = tmp_path / "crates/orrery-x/tests/limits.rs"
    source.parent.mkdir(parents=True)
    source.write_text(
        '#[test]\n#[cfg(target_os = "linux")]\nfn case() {}\n#[test]\nfn other() {}\n'
    )
    digest = hashlib.sha256(source.read_bytes()).hexdigest()

    def row(function: str, line: int, **extra: str) -> dict[str, Any]:
        return {
            "assertion_lines": [],
            "assertions": [],
            "end_line": line,
            "file": "crates/orrery-x/tests/limits.rs",
            "function": function,
            "helpers": [],
            "id": f"rust:orrery-x:limits::{function}",
            "layer": "U",
            "line": line,
            "name": function,
            "review": "read",
            "runner": "cargo",
            "source_sha256": digest,
            **extra,
        }

    directory = tmp_path / "existing"
    directory.mkdir()

    def read(*rows: dict[str, Any]) -> list[dict[str, Any]]:
        info = {"command": "list", "count": 0}
        runners = {runner: dict(info) for runner in ("pytest", "node", "vitest")}
        runners["cargo"] = {"command": "list", "count": len(rows)}
        meta = {
            "reviewed_revision": "0" * 40,
            "runners": runners,
            "schema_version": 1,
            "status": "discovered-not-executed",
        }
        (directory / "meta.json").write_text(json.dumps(meta))
        storage.write_records(directory / "cargo.jsonl", list(rows))
        for runner in ("pytest", "node", "vitest"):
            storage.write_records(directory / f"{runner}.jsonl", [])
        records: list[dict[str, Any]] = existing.read_existing(directory, set(), tmp_path)
        return records

    assert len(read(row("case", 3, target_os="linux"), row("other", 5))) == 2
    with pytest.raises(ValueError, match="target_os differs"):
        read(row("case", 3), row("other", 5))
    with pytest.raises(ValueError, match="target_os differs"):
        read(row("case", 3, target_os="macos"), row("other", 5))
    with pytest.raises(ValueError, match="target_os differs"):
        read(row("case", 3, target_os="linux"), row("other", 5, target_os="linux"))


def scenario_row(*ids: str) -> dict[str, Any]:
    return {"sources": [{"id": f"IO:{identifier}"} for identifier in ids]}


def scenario_record(identifier: str, **fields: Any) -> dict[str, Any]:
    return {
        "id": identifier,
        "verdict": "exercised",
        "basis": "reading",
        "tests": [],
        "missing": "",
        **fields,
    }


def test_named_scenarios_need_one_valid_record_each_and_chains_do_not_count(tmp_path: Path) -> None:
    scenarios = importlib.import_module("tools.registry.scenarios")
    path = tmp_path / "scenarios.jsonl"
    rows = [scenario_row("LS-01", "RP-08", "CH-1")]
    partly = scenario_record("RP-08", verdict="partly", basis="test", tests=["t"], missing="m")
    storage.write_records(path, [scenario_record("LS-01"), partly])
    read = scenarios.read_scenarios(path, rows, {"t"})
    assert scenarios.summary(read) == {
        "total": 2,
        "exercised": 1,
        "partly": 1,
        "not_exercised": 0,
        "named_by_tests": 1,
    }
    assert (
        "2 named scenarios: 1 exercised, 1 partly" in scenarios.markdown(scenarios.summary(read))[2]
    )


@pytest.mark.parametrize(
    ("record", "message"),
    [
        (scenario_record("LS-01", verdict="done"), "invalid scenario verdict"),
        (scenario_record("LS-01", tests=["absent"]), "unknown tests"),
        (scenario_record("LS-01", basis="test"), "names its test"),
        (scenario_record("LS-01", missing="m"), "only an incomplete scenario"),
        (scenario_record("LS-01", verdict="partly"), "only an incomplete scenario"),
        (scenario_record("LS-02"), "named scenarios differ"),
    ],
)
def test_named_scenario_records_are_refused_when_they_claim_too_much(
    tmp_path: Path, record: dict[str, Any], message: str
) -> None:
    scenarios = importlib.import_module("tools.registry.scenarios")
    path = tmp_path / "scenarios.jsonl"
    storage.write_records(path, [record])
    with pytest.raises(ValueError, match=message):
        scenarios.read_scenarios(path, [scenario_row("LS-01")], {"t"})


def family_files(tmp_path: Path) -> tuple[Path, Path]:
    contract = tmp_path / "contract.md"
    contract.write_text(
        "### Other\n\n| 9 Not this | x |\n\n### Fences\n\n"
        "| F-DEL | Required outcome |\n| --- | --- |\n"
        "| 1 Project → rule | A. |\n| 2 Dataset → rule | B. |\n\n### Next\n\n| 3 No | x |\n"
    )
    family = tmp_path / "f.toml"
    family.write_text(
        """schema_version = 1
family = "F"
contract = "contract.md"
heading = "### Fences"
kill_points = ["kill"]

[[row]]
row = 1
name = "Project → rule"
tests = ["one"]
orders = ["race"]

[[row]]
row = 2
name = "Dataset → rule"
tests = ["two"]
orders = []
"""
    )
    return contract, family


def test_a_family_matches_its_contract_table_and_the_inventory(tmp_path: Path) -> None:
    _, family = family_files(tmp_path)
    known = {"one", "two", "race", "kill"}
    assert families.validate_family(family, known, tmp_path) == {
        "family": "F",
        "rows": 2,
        "rows_with_both_orders": 1,
        "kill_points": 1,
        "tests": 4,
    }
    assert families.validate_families(tmp_path, known, tmp_path)[0]["family"] == "F"
    assert "| F | 2 | 1 | 1 |" in families.markdown(
        families.validate_families(tmp_path, known, tmp_path)
    )


def test_a_contract_row_without_a_family_row_fails(tmp_path: Path) -> None:
    contract, family = family_files(tmp_path)
    known = {"one", "two", "race", "kill"}
    contract.write_text(
        contract.read_text().replace("\n\n### Next", "\n| 4 New | C. |\n\n### Next")
    )
    with pytest.raises(ValueError, match="differs from its contract table"):
        families.validate_family(family, known, tmp_path)


def test_a_renamed_row_or_an_unknown_test_fails(tmp_path: Path) -> None:
    _, family = family_files(tmp_path)
    with pytest.raises(ValueError, match="names unknown tests"):
        families.validate_family(family, {"one", "two", "race"}, tmp_path)
    family.write_text(family.read_text().replace('name = "Dataset → rule"', 'name = "Other"'))
    with pytest.raises(ValueError, match="differs from its contract table"):
        families.validate_family(family, {"one", "two", "race", "kill"}, tmp_path)


def test_a_family_needs_a_test_for_every_row(tmp_path: Path) -> None:
    _, family = family_files(tmp_path)
    family.write_text(family.read_text().replace('tests = ["two"]', "tests = []"))
    with pytest.raises(ValueError, match="family tests"):
        families.validate_family(family, {"one", "race", "kill"}, tmp_path)


def test_the_committed_f_del_family_covers_every_row_of_the_contract() -> None:
    table = families.contract_rows(
        REPO / "docs/contracts/data-model.md", "### 12.1 Deletion fences and retained history"
    )
    assert sorted(table) == list(range(1, 27))


def test_readme_states_the_counts_of_the_rows() -> None:
    """Prose counts sit outside the checked meta counts, so they are read here."""
    rows = [
        json.loads(line)
        for runner in ("cargo", "pytest", "node", "vitest")
        for line in (REPO / f"tests/registry/existing-tests/{runner}.jsonl")
        .read_text()
        .splitlines()
    ]
    runners = Counter(row["runner"] for row in rows)
    empty = sum(not row["assertions"] for row in rows)
    text = " ".join((REPO / "tests/registry/README.md").read_text().split())
    for stated in (
        f"records **{len(rows):,}** runner-discovered cases",
        f"{runners['cargo']:,} Rust, {runners['pytest']:,} pytest",
        f"{runners['node']} Node e2e and one UI test",
        f"maps {len(rows) - empty:,} tests and retains {empty:,} with empty mappings",
    ):
        assert stated in text
    assert runners["vitest"] == 1
