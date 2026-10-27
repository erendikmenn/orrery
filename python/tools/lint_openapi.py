"""Lint orrery's OpenAPI contract (api/openapi.yaml).

Usage: python tools/lint_openapi.py <path to openapi.yaml>

Two layers of checks:

1. Validity: the document must validate against the OpenAPI 3.1 schema
   (openapi-spec-validator, which also resolves every $ref and checks path
   parameters).
2. Contract rules for orrery's API, in the spirit of Redocly's recommended
   ruleset: unique camelCase operation ids; a summary, declared tags, a 2xx
   and a 4xx response on every operation; described parameters; known
   security schemes; no unused tags or components; resolvable local $refs;
   the server mounted at /api/v1.

Prints one line per problem and exits 1 if there is any.
"""

from __future__ import annotations

import re
import sys
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import yaml
from openapi_spec_validator import validate
from openapi_spec_validator.validation.exceptions import OpenAPIValidationError

HTTP_METHODS = ("get", "put", "post", "delete", "options", "head", "patch", "trace")
COMPONENT_KINDS = ("schemas", "parameters", "responses", "securitySchemes")
OPERATION_ID = re.compile(r"^[a-z][A-Za-z0-9]*$")


def iter_refs(node: Any, pointer: str = "#") -> Iterator[tuple[str, str]]:
    """Yields (location, target) for every $ref in the document."""
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "$ref" and isinstance(value, str):
                yield pointer, value
            else:
                yield from iter_refs(value, f"{pointer}/{key}")
    elif isinstance(node, list):
        for index, value in enumerate(node):
            yield from iter_refs(value, f"{pointer}/{index}")


def resolve_pointer(document: dict[str, Any], ref: str) -> bool:
    """Whether a local reference like '#/components/schemas/Uuid' resolves."""
    if not ref.startswith("#/"):
        return False
    node: Any = document
    for raw in ref[2:].split("/"):
        part = raw.replace("~1", "/").replace("~0", "~")
        if not isinstance(node, dict) or part not in node:
            return False
        node = node[part]
    return True


def iter_operations(document: dict[str, Any]) -> Iterator[tuple[str, str, dict[str, Any]]]:
    for path, item in (document.get("paths") or {}).items():
        for method in HTTP_METHODS:
            if method in item:
                yield path, method, item[method]


def lint_contract(document: dict[str, Any]) -> list[str]:
    """The contract rules; returns problems as 'location: message' strings."""
    problems: list[str] = []
    info = document.get("info") or {}
    for field in ("title", "version", "license"):
        if field not in info:
            problems.append(f"#/info: missing {field}")

    servers = document.get("servers") or []
    if not servers or not all(str(s.get("url", "")).endswith("/api/v1") for s in servers):
        problems.append("#/servers: every server URL must end with /api/v1")

    declared_tags = [tag.get("name") for tag in document.get("tags") or []]
    if len(declared_tags) != len(set(declared_tags)):
        problems.append("#/tags: duplicate tag names")
    for tag in document.get("tags") or []:
        if not tag.get("description"):
            problems.append(f"#/tags/{tag.get('name')}: missing description")

    schemes = set((document.get("components") or {}).get("securitySchemes") or {})
    used_tags: set[str] = set()
    used_schemes: set[str] = set()
    operation_ids: dict[str, str] = {}

    def check_security(location: str, requirements: list[dict[str, Any]]) -> None:
        for requirement in requirements:
            for name in requirement:
                used_schemes.add(name)
                if name not in schemes:
                    problems.append(f"{location}: unknown security scheme {name}")

    check_security("#/security", document.get("security") or [])

    for path, method, operation in iter_operations(document):
        where = f"{method.upper()} {path}"
        operation_id = operation.get("operationId")
        if not operation_id:
            problems.append(f"{where}: missing operationId")
        elif not OPERATION_ID.match(operation_id):
            problems.append(f"{where}: operationId {operation_id!r} is not camelCase")
        elif operation_id in operation_ids:
            problems.append(
                f"{where}: operationId {operation_id!r} also used by {operation_ids[operation_id]}"
            )
        else:
            operation_ids[operation_id] = where
        if not operation.get("summary"):
            problems.append(f"{where}: missing summary")
        tags = operation.get("tags") or []
        if not tags:
            problems.append(f"{where}: missing tags")
        for tag in tags:
            used_tags.add(tag)
            if tag not in declared_tags:
                problems.append(f"{where}: tag {tag!r} is not declared in #/tags")
        codes = [str(code) for code in (operation.get("responses") or {})]
        if not any(code.startswith("2") for code in codes):
            problems.append(f"{where}: no 2xx response")
        if not any(code.startswith("4") for code in codes):
            problems.append(f"{where}: no 4xx response")
        check_security(where, operation.get("security") or [])
        item = document["paths"][path]
        for parameter in [*(item.get("parameters") or []), *(operation.get("parameters") or [])]:
            if "$ref" in parameter:
                continue
            if not parameter.get("description"):
                problems.append(f"{where}: parameter {parameter.get('name')!r} has no description")

    for tag in declared_tags:
        if tag not in used_tags:
            problems.append(f"#/tags: tag {tag!r} is not used by any operation")
    for scheme in schemes - used_schemes:
        problems.append(f"#/components/securitySchemes/{scheme}: not used")

    components = document.get("components") or {}
    for kind in ("parameters",):
        for name, parameter in (components.get(kind) or {}).items():
            if not parameter.get("description"):
                problems.append(f"#/components/{kind}/{name}: missing description")

    referenced = set()
    for location, ref in iter_refs(document):
        referenced.add(ref)
        if not resolve_pointer(document, ref):
            problems.append(f"{location}: unresolvable $ref {ref}")
    for kind in COMPONENT_KINDS:
        if kind == "securitySchemes":
            continue
        for name in components.get(kind) or {}:
            if f"#/components/{kind}/{name}" not in referenced:
                problems.append(f"#/components/{kind}/{name}: not used")
    return problems


def lint(path: Path) -> list[str]:
    """All problems of the OpenAPI document at `path`."""
    document = yaml.safe_load(path.read_text(encoding="utf-8"))
    if not isinstance(document, dict):
        return [f"{path}: not a YAML mapping"]
    if not str(document.get("openapi", "")).startswith("3.1."):
        return [f"{path}: must be OpenAPI 3.1"]
    try:
        validate(document)
    except OpenAPIValidationError as error:
        return [f"{path}: invalid OpenAPI 3.1: {error.message}"]
    return lint_contract(document)


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print("usage: lint_openapi.py <openapi.yaml>", file=sys.stderr)
        return 2
    path = Path(argv[1])
    problems = lint(path)
    for problem in problems:
        print(problem)
    if problems:
        print(f"{path}: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    print(f"{path}: valid OpenAPI 3.1, contract rules pass")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
