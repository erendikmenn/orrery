"""Tests for tools/lint_openapi.py."""

from __future__ import annotations

import copy
import importlib.util
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

import pytest
import yaml

TOOLS = Path(__file__).resolve().parents[1]
REPO = TOOLS.parents[1]


def load_linter() -> ModuleType:
    spec = importlib.util.spec_from_file_location("lint_openapi", TOOLS / "lint_openapi.py")
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["lint_openapi"] = module
    spec.loader.exec_module(module)
    return module


linter = load_linter()

MINIMAL: dict[str, Any] = {
    "openapi": "3.1.0",
    "info": {"title": "t", "version": "1", "license": {"name": "x", "identifier": "MIT"}},
    "servers": [{"url": "http://127.0.0.1:8484/api/v1"}],
    "security": [{"ApiKey": []}],
    "tags": [{"name": "Things", "description": "Things."}],
    "paths": {
        "/things/{thing_id}": {
            "get": {
                "tags": ["Things"],
                "operationId": "getThing",
                "summary": "Get a thing",
                "parameters": [
                    {
                        "name": "thing_id",
                        "in": "path",
                        "required": True,
                        "description": "Thing id.",
                        "schema": {"$ref": "#/components/schemas/Uuid"},
                    }
                ],
                "responses": {
                    "200": {"description": "ok"},
                    "404": {"description": "missing"},
                },
            }
        }
    },
    "components": {
        "securitySchemes": {"ApiKey": {"type": "apiKey", "in": "header", "name": "x-api-key"}},
        "schemas": {"Uuid": {"type": "string", "format": "uuid"}},
    },
}


def test_the_repository_contract_passes() -> None:
    assert linter.lint(REPO / "api" / "openapi.yaml") == []


def test_a_minimal_document_passes(tmp_path: Path) -> None:
    path = tmp_path / "openapi.yaml"
    path.write_text(yaml.safe_dump(MINIMAL))
    assert linter.lint(path) == []


@pytest.mark.parametrize(
    ("mutate", "expected"),
    [
        (
            lambda d: d["paths"]["/things/{thing_id}"]["get"].pop("operationId"),
            "missing operationId",
        ),
        (
            lambda d: d["paths"]["/things/{thing_id}"]["get"]["responses"].pop("404"),
            "no 4xx response",
        ),
        (lambda d: d["paths"]["/things/{thing_id}"]["get"].update(tags=["Other"]), "not declared"),
        (lambda d: d["components"]["schemas"].update(Unused={"type": "string"}), "not used"),
        (lambda d: d["servers"][0].update(url="http://x/api"), "/api/v1"),
        (lambda d: d["security"][0].update(Nope=[]), "unknown security scheme"),
    ],
)
def test_contract_rules_catch_problems(tmp_path: Path, mutate: Any, expected: str) -> None:
    document = copy.deepcopy(MINIMAL)
    mutate(document)
    path = tmp_path / "openapi.yaml"
    path.write_text(yaml.safe_dump(document))
    problems = linter.lint(path)
    assert any(expected in problem for problem in problems), problems


def test_invalid_openapi_is_reported(tmp_path: Path) -> None:
    document = copy.deepcopy(MINIMAL)
    document["paths"]["/things/{thing_id}"]["get"]["responses"] = "not a mapping"
    path = tmp_path / "openapi.yaml"
    path.write_text(yaml.safe_dump(document))
    problems = linter.lint(path)
    assert len(problems) == 1
    assert "invalid OpenAPI 3.1" in problems[0]
