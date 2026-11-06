"""The strict view of api/openapi.yaml that answers are validated against."""

from __future__ import annotations

import copy
from typing import Any

import httpx
import jsonschema  # type: ignore[import-untyped]
import yaml

from security.contracts import OPENAPI, Operation, resolve

DOCUMENT: dict[str, Any] = yaml.safe_load(OPENAPI.read_text())
# The conventions of info.description: any operation may answer these.
GENERIC_STATUSES = {"400", "413", "415", "429", "501", "503"}


def _strict(node: Any, branch: bool = False) -> Any:
    """No undeclared property, the rule of crates/orrery-api/tests/openapi.rs."""
    if isinstance(node, list):
        return [_strict(item) for item in node]
    if not isinstance(node, dict):
        return node
    result = {key: _strict(value) for key, value in node.items()}
    if "allOf" in node:
        result["allOf"] = [_strict(item, branch=True) for item in node["allOf"]]
    if "properties" in node and not branch and "additionalProperties" not in node:
        result["unevaluatedProperties"] = False
    return result


def _member_names(node: Any, names: set[str]) -> None:
    if isinstance(node, dict):
        for branch in node.get("allOf", []):
            if "$ref" in branch:
                names.add(branch["$ref"].rsplit("/", 1)[1])
        for value in node.values():
            _member_names(value, names)
    elif isinstance(node, list):
        for value in node:
            _member_names(value, names)


def _strict_components() -> dict[str, Any]:
    schemas = DOCUMENT["components"]["schemas"]
    members: set[str] = set()
    _member_names(schemas, members)
    strict = {
        name: _strict(schema, branch=name in members)
        for name, schema in copy.deepcopy(schemas).items()
    }
    return {"components": {"schemas": strict}}


COMPONENTS = _strict_components()


def declared(op: Operation) -> dict[str, Any]:
    item = DOCUMENT["paths"][op.path.removeprefix("/api/v1")]
    return {
        status: resolve(response, DOCUMENT)
        for status, response in item[op.method.lower()]["responses"].items()
    }


def validate_answer(op: Operation, answer: httpx.Response) -> None:
    """The status is declared or conventional and the JSON body fits its schema."""
    status = str(answer.status_code)
    responses = declared(op)
    assert status in responses or status in GENERIC_STATUSES, (op.label, status)
    content = responses.get(status, {}).get("content", {}).get("application/json")
    if not content:
        if answer.status_code >= 400:
            error = {"$ref": "#/components/schemas/Error", **COMPONENTS}
            jsonschema.validate(answer.json(), error, cls=jsonschema.Draft202012Validator)
        return
    assert answer.headers["content-type"].startswith("application/json"), op.label
    schema = {**_strict(content["schema"]), **COMPONENTS}
    jsonschema.validate(answer.json(), schema, cls=jsonschema.Draft202012Validator)
