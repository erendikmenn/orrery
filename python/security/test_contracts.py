"""The generator must notice contract growth without reading product routes."""

from dataclasses import asdict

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
