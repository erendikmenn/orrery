"""The generator must notice contract growth without reading product routes."""

from dataclasses import asdict

import pytest
import yaml

from security.contracts import COMPAT, OPENAPI, Operation, compat, inventory, native


def test_every_openapi_operation_and_id_parameter_is_generated() -> None:
    document = yaml.safe_load(OPENAPI.read_text())
    operations = native(document)
    expected = {
        (method.upper(), "/api/v1" + path)
        for path, item in document["paths"].items()
        for method in item
        if method in {"get", "post", "put", "patch", "delete"}
    }
    assert {(op.method, op.path) for op in operations} == expected
    document["paths"]["/new/{run_id}"] = {
        "get": {
            "parameters": [
                {"in": "path", "name": "run_id", "schema": {"type": "string", "format": "uuid"}},
                {
                    "in": "query",
                    "name": "dataset_id",
                    "schema": {"type": "string", "format": "uuid"},
                },
            ]
        }
    }
    [added] = [op for op in native(document) if op.path == "/api/v1/new/{run_id}"]
    assert {(p.location, p.name) for p in added.parameters} == {
        ("path", "run_id"),
        ("query", "dataset_id"),
    }


def test_compat_route_growth_and_repeated_placeholders_are_detected() -> None:
    operations = compat(COMPAT.read_text() + "\n`GET /new/{run_id}`\n")
    assert any(op.path == "/langsmith/new/{run_id}" for op in operations)
    [delete] = [
        op
        for op in operations
        if op.method == "DELETE"
        and op.path == "/langsmith/annotation-queues/{queue_id}/runs/{item_id}"
    ]
    assert len(delete.parameters) == 2


def test_inventory_is_deterministic_and_has_both_surfaces() -> None:
    first = inventory()
    assert [asdict(op) for op in first] == [asdict(op) for op in inventory()]
    assert len({op.label for op in first}) == len(first)
    assert len(first) > 120
    assert all(isinstance(op, Operation) and op.source for op in first)


def test_native_operation_table_agrees_in_both_directions() -> None:
    """Separate agreement check; the generator above never reads this table."""
    import re

    from security.contracts import ROOT

    source = (ROOT / "crates/orrery-api/src/v1/mod.rs").read_text()
    served = {
        (method.upper(), "/api/v1" + path)
        for method, path in re.findall(
            r'\.serve\(\s*(get|post|put|patch|delete),\s*"([^"]+)"', source
        )
    }
    documented = {(op.method, op.path) for op in inventory() if op.path.startswith("/api/v1/")}
    assert served == documented


def test_langsmith_router_agrees_in_both_directions() -> None:
    import re

    from security.contracts import ROOT

    source = "\n".join(
        path.read_text()
        for path in (ROOT / "crates/orrery-api/src").rglob("*.rs")
        if "/tests/" not in str(path)
    )
    source = source.replace(
        "crate::otlp::http::LANGSMITH_TRACES_PATH", '"/langsmith/otel/v1/traces"'
    )
    source = source.replace("attachments::ATTACHMENT_ROUTE", '"/langsmith/attachments/{token}"')
    served: set[tuple[str, str]] = set()
    for match in re.finditer(r'\.route\(\s*"(/langsmith/[^"*]+)"\s*,', source):
        start = match.end()
        depth, end = 1, start
        while depth and end < len(source):
            depth += (source[end] == "(") - (source[end] == ")")
            end += 1
        path = match[1].replace("{session_id}", "{project_id}")
        served.update(
            (method.upper(), path)
            for method in re.findall(r"\b(get|post|patch|delete|put)\(", source[start:end])
        )
    documented = {
        (op.method, op.path)
        for op in inventory()
        if op.path.startswith("/langsmith/") and not op.p2
    }
    assert served == documented


def test_a_new_uuid_query_cannot_silently_escape_the_matrix() -> None:
    document = yaml.safe_load(OPENAPI.read_text())
    document["paths"]["/new"] = {
        "get": {
            "parameters": [
                {"in": "query", "name": "new_owner", "schema": {"type": "string", "format": "uuid"}}
            ]
        }
    }
    with pytest.raises(ValueError, match="unclassified contract query identifier"):
        native(document)
