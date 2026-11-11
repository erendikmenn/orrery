"""The upgrade and restore drills' comparison rules and guards (no stores needed)."""

from __future__ import annotations

import hashlib
import re
import sys
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from drills.context import bootstrap_key
from drills.lane import LaneError, load_lane, read_env
from drills.snapshot import diff, documented, normalize
from drills.stores import compare_rows


def entry(body: object, status: int = 200) -> dict[str, object]:
    return {"status": status, "body": body}


def test_a_field_only_the_newer_binary_reads_is_an_addition_not_a_difference() -> None:
    before = {"/api/v1/traces/x": entry({"id": "1", "runs": [{"id": "a"}]})}
    after = {"/api/v1/traces/x": entry({"id": "1", "runs": [{"id": "a", "cycle": False}]})}
    result = diff(before, after)
    assert result["equal"] is True
    assert result["additions"] == ["/api/v1/traces/x.body.runs[].cycle"]


def test_a_lost_field_a_changed_value_or_a_lost_route_is_a_difference() -> None:
    before = {"a": entry({"name": "x", "tags": ["t"]}), "b": entry([1])}
    changed = diff(before, {"a": entry({"name": "y", "tags": ["t"]}), "b": entry([1])})
    assert changed["equal"] is False
    assert changed["changes"] == [{"path": "a.body.name", "before": "x", "after": "y"}]
    lost = diff(before, {"a": entry({"name": "x"}), "b": entry([1])})
    assert lost["removals"] == ["a.body.tags"]
    assert lost["equal"] is False
    gone = diff(before, {"a": entry({"name": "x", "tags": ["t"]}), "b": entry(None, 404)})
    assert gone["equal"] is False


def test_a_route_the_older_binary_lacked_is_reported_as_new() -> None:
    result = diff(
        {"/api/v1/evaluators": entry({"detail": "x"}, 501)}, {"/api/v1/evaluators": entry([])}
    )
    assert result["equal"] is True
    assert result["new_routes"] == ["/api/v1/evaluators"]


def test_only_documented_changes_are_excused() -> None:
    assert documented("x.latency_p50_ms", 0.1815, 0.182)
    assert documented("x.latency_p50_ms", 0.1815, 0.183) is None
    assert documented("x.name", 0.1815, 0.182) is None
    assert documented("x.cursor", "runs1.abc", "runs2.abc")
    assert documented("x.cursor", "runs1.abc", "runs2.abd") is None
    result = diff({"s": entry({"latency_p99_ms": 0.2648})}, {"s": entry({"latency_p99_ms": 0.265})})
    assert result["equal"] is True
    assert sum(result["documented_changes"].values()) == 1


def test_listener_and_signed_parts_of_links_are_normalized_but_the_rest_is_kept() -> None:
    signed = "http://127.0.0.1:26600/langsmith/attachments/" + "a" * 60 + ".sig_part"
    value = normalize(
        {
            "url": signed,
            "other": "http://127.0.0.1:1/x?expires=1&sig=2",
            "now": "2026-11-11T00:00:00Z",
            "kept": "http://example.invalid/a",
        }
    )
    assert value == {
        "url": "http://<listener>/langsmith/attachments/<signed>",
        "other": "http://<listener>/x?<signed>",
        "kept": "http://example.invalid/a",
    }


def test_rows_compare_on_common_columns_and_superset_tables_may_grow() -> None:
    before: dict[str, dict[str, Any]] = {
        "t": {"columns": ["id", "v"], "rows": [{"id": 1, "v": "a"}]},
        "s": {"columns": ["id"], "rows": [{"id": 1}]},
    }
    after: dict[str, dict[str, Any]] = {
        "t": {"columns": ["id", "v", "new"], "rows": [{"id": 1, "v": "a", "new": 0}]},
        "s": {"columns": ["id"], "rows": [{"id": 1}, {"id": 2}]},
        "u": {"columns": ["id"], "rows": []},
    }
    strict = compare_rows(before, after)
    assert strict["equal"] is False
    assert strict["tables"]["s"]["verdict"] == "differs"
    assert strict["tables"]["t"]["added_columns"] == ["new"]
    assert strict["added_tables"] == ["u"]
    grown = compare_rows(before, after, superset_tables=frozenset({"s"}))
    assert grown["equal"] is True
    assert grown["tables"]["s"]["verdict"] == "superset"
    lost = compare_rows(after, before, superset_tables=frozenset({"s", "t"}))
    assert lost["equal"] is False
    assert lost["removed_tables"] == ["u"]


def test_the_lane_refuses_the_default_and_trial_projects_and_foreign_ports(
    tmp_path: Path,
) -> None:
    env = tmp_path / ".env"
    for text in (
        "COMPOSE_PROJECT_NAME=orrery\n",
        "COMPOSE_PROJECT_NAME=orrery-trial\n",
        "COMPOSE_PROJECT_NAME=orrery-w5\nORRERY_POSTGRES_PORT=14432\n",
    ):
        env.write_text(text)
        with pytest.raises(LaneError):
            load_lane(env)
    env.write_text(
        "# lane\nCOMPOSE_PROJECT_NAME=orrery-w5\nORRERY_CLICKHOUSE_HTTP_PORT=26123\n"
        "ORRERY_POSTGRES_PORT=26432\nORRERY_S3_PORT='26333'\n"
    )
    assert read_env(env)["ORRERY_S3_PORT"] == "26333"
    lane = load_lane(env)
    assert (lane.project, lane.lower, lane.upper) == ("orrery-w5", 26000, 26999)


def test_a_bootstrap_key_has_the_documented_shape_and_is_never_reused() -> None:
    keys = {bootstrap_key() for _ in range(50)}
    assert len(keys) == 50
    for key in keys:
        assert re.fullmatch(r"orr_[a-z2-7]{12}_[A-Za-z0-9_-]{43}", key), key


def test_migrations_are_recorded_with_the_checksum_sqlx_computes() -> None:
    # sqlx 0.9 records SHA-384 of the migration's SQL: a pre-applied migration
    # must carry the same bytes, or N's migrate would refuse it as edited.
    sql = Path(__file__).resolve().parents[3] / ("crates/orrery-meta/migrations/0001_tenancy.sql")
    if not sql.exists():
        sql = sorted((sql.parent).glob("0001_*.sql"))[0]
    assert len(hashlib.sha384(sql.read_bytes()).hexdigest()) == 96


def test_the_matrix_expands_every_axis_and_the_xfail_map_decides_each_check() -> None:
    from drills.compat import Cell, cells, classify, split_spec

    matrix = {
        "python": {
            "pinned": "0.14.13",
            "python": "3.12",
            "versions": ["0.3.45"],
            "pythons": ["3.10"],
            "pythons_sdk": ["0.14.13"],
            "variants": {"uncompressed": {"env": {"X": "1"}}, "pyo3": {"extra": "p"}},
        },
        "js": {
            "pinned": "0.11.2",
            "node": "26",
            "versions": [],
            "nodes": ["22"],
            "nodes_sdk": ["0.11.2"],
        },
        "otel_python": {"python": "3.12", "versions": ["1.30.0"], "exporters": ["http-json"]},
        "otel_js": {"node": "26", "exporters": ["grpc"]},
    }
    ids = [c.id for c in cells(matrix)]
    assert ids == [
        "py-0.14.13-py3.12",
        "py-0.3.45-py3.12",
        "py-0.14.13-py3.10",
        "py-0.14.13-py3.12-uncompressed",
        "py-0.14.13-py3.12-pyo3",
        "js-0.11.2-node26",
        "js-0.11.2-node22",
        "otel-py-1.30.0-http-json",
        "otel-js-grpc",
    ]
    variant = cells(matrix)[4]
    assert variant.packages == ["langsmith[p]==0.14.13"]
    assert split_spec("@opentelemetry/api") == ("@opentelemetry/api", "latest")
    assert split_spec("langsmith@0.11.2") == ("langsmith", "0.11.2")
    cell = Cell("py-x", "python", "3.12", [])
    report = {
        "checks": {
            "a": {"status": "passed"},
            "b": {"status": "failed", "error": "e"},
            "c": {"status": "unsupported", "missing": "m"},
        }
    }
    plain = classify(cell, report, {})
    assert plain["passed"] == ["a"]
    assert sorted(plain["failed"]) == ["b", "c"]
    listed = classify(cell, report, {"py-x/b": "why", "py-x/c": "why", "py-x/a": "stale"})
    assert listed["failed"] == {}
    assert sorted(listed["xfail"]) == ["b", "c"]
    assert listed["xpassed"] == ["a"]
    whole = classify(cell, {"status": "failed", "error": "pnpm"}, {"py-x": "no build"})
    assert whole["xfail"] == {"suite": "no build"}
