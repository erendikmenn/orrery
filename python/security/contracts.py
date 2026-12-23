"""Generate the attack surface from published contracts, never application routing.

The Markdown contract is prose rather than OpenAPI. Its explicit METHOD /path
references are the route list; the small query overlay below transcribes the
named query parameters in sections 5-10. Unknown path parameters fail closed.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

ROOT = Path(__file__).resolve().parents[2]
METHODS = {"get", "post", "put", "patch", "delete"}
OPENAPI = ROOT / "api/openapi.yaml"
COMPAT = ROOT / "docs/contracts/langsmith-compat.md"

# These are query parameter semantics, not a route inventory. Every entry must
# resolve to a route extracted from the document, checked by the generator.
LS_QUERIES = {
    ("GET", "/sessions"): {"id": "project_id", "reference_dataset": "dataset_id"},
    ("GET", "/feedback"): {"run": "run_id", "key": "feedback_key"},
    ("GET", "/feedback-configs"): {"key": "feedback_key"},
    ("DELETE", "/feedback-configs"): {"feedback_key": "feedback_key"},
    ("GET", "/datasets"): {"id": "dataset_id"},
    ("GET", "/datasets/{dataset_id}/version"): {"tag": "tag", "as_of": "as_of"},
    ("GET", "/examples"): {"dataset": "dataset_id", "id": "example_id", "as_of": "as_of"},
    ("GET", "/examples/{example_id}"): {"as_of": "as_of"},
    ("DELETE", "/examples"): {"example_ids": "example_id"},
    ("GET", "/annotation-queues"): {"ids": "queue_id"},
}
COLLECTIONS = {
    "runs": "run_id",
    "sessions": "project_id",
    "datasets": "dataset_id",
    "examples": "example_id",
    "feedback": "feedback_id",
    "annotation-queues": "queue_id",
}
IDENTIFIERS = {
    "workspace_id",
    "project_id",
    "run_id",
    "trace_id",
    "thread_id",
    "feedback_id",
    "feedback_key",
    "dataset_id",
    "example_id",
    "experiment_id",
    "evaluator_id",
    "revision",
    "rule_id",
    "queue_id",
    "item_id",
    "credential_id",
    "api_key_id",
    "job_id",
    "deletion_id",
    "replay_id",
    "tag",
    "version",
    "as_of",
    "name",
    "index",
    "token",
}
# Prose documents these as intentionally unimplemented P2 surfaces (§7.2, §9,
# §10.1). They stay in the inventory, with an explicit 501 oracle.
P2_FRAGMENTS = (
    "/settings",
    "/datasets/comparative",
    "/runs/rules",
    "/feedback/tokens",
    "/insights",
    "/share",
    "/public/",
    "/runs/stats",
    "/runs/group",
    "/versions/diff",
    "/splits",
    "/datasets/upload",
    "/openai_ft",
    "/v1/platform/examples/multipart",
    "/v1/platform/datasets/examples/delete",
)


@dataclass(frozen=True)
class Parameter:
    location: str
    name: str
    resource: str


@dataclass
class Operation:
    method: str
    path: str
    parameters: list[Parameter]
    body: dict[str, Any]
    query: dict[str, Any]
    source: str
    public: bool = False
    p2: bool = False

    @property
    def label(self) -> str:
        return f"{self.method} {self.path}"


def resolve(schema: dict[str, Any], document: dict[str, Any]) -> dict[str, Any]:
    while "$ref" in schema:
        node: Any = document
        for part in schema["$ref"].removeprefix("#/").split("/"):
            node = node[part]
        schema = node
    return schema


def resource(name: str) -> str | None:
    if name == "reference_dataset_id":
        return "dataset_id"
    if name == "key":
        return "feedback_key"
    return name if name in IDENTIFIERS else None


def native(document: dict[str, Any]) -> list[Operation]:
    operations = []
    for path, item in document["paths"].items():
        for method, definition in item.items():
            if method not in METHODS:
                continue
            parameters = []
            query = {}
            for raw in item.get("parameters", []) + definition.get("parameters", []):
                param = resolve(raw, document)
                location, name = param["in"], param["name"]
                schema = resolve(param.get("schema", {}), document)
                item_schema = resolve(schema.get("items", {}), document)
                if (
                    location == "query"
                    and not resource(name)
                    and (
                        name.endswith(("_id", "_ids"))
                        or schema.get("format") == "uuid"
                        or item_schema.get("format") == "uuid"
                    )
                ):
                    raise ValueError(f"unclassified contract query identifier: {path} {name}")
                if location == "path" and name != "field" and not resource(name):
                    raise ValueError(f"unclassified contract path parameter: {path} {name}")
                if location in ("path", "query") and (kind := resource(name)):
                    parameters.append(Parameter(location, name, kind))
                if location == "query" and param.get("required"):
                    query[name] = param["schema"]
            body = resolve(definition.get("requestBody", {}), document)
            body = body.get("content", {}).get("application/json", {}).get("schema", {})
            operations.append(
                Operation(
                    method.upper(), "/api/v1" + path, parameters, body, query, "api/openapi.yaml"
                )
            )
    return operations


def canonical(path: str) -> str:
    parts = path.split("/")
    for index, part in enumerate(parts):
        if part == "{id}":
            collection = parts[index - 1]
            # The SDK route uses {id} twice; the second is an item/run id.
            kind = (
                "item_id"
                if collection == "runs" and "annotation-queues" in parts
                else (COLLECTIONS[collection])
            )
            parts[index] = "{" + kind + "}"
    return "/".join(parts)


def compat(markdown: str) -> list[Operation]:
    markdown = markdown.replace("/sessions/{experiment id}", "/sessions/{id}")
    # §4.9 explicitly describes the HTTP protobuf exporter rather than spelling
    # METHOD /path. Its standard HTTP method is POST (OTLP contract §11.3).
    if "exports spans with the OTLP/HTTP protobuf exporter to" in markdown:
        markdown += "\nPOST /otel/v1/traces\n"
    found: dict[tuple[str, str], Operation] = {}
    pattern = (
        r"\b((?:GET|POST|PATCH|PUT|DELETE)(?:\|(?:GET|POST|PATCH|PUT|DELETE))*) (/[^\s`?\[),;]+)"
    )
    for match in re.finditer(pattern, markdown):
        path = canonical(match[2].rstrip("."))
        if path.startswith(("/api/", "/o/")) or "..." in path or "…" in path:
            continue
        if path.startswith("/langsmith/"):
            path = path.removeprefix("/langsmith")
        for method in match[1].split("|"):
            parameters = []
            for name in re.findall(r"\{([^}]+)\}", path):
                if name not in IDENTIFIERS:
                    raise ValueError(f"unclassified compatibility parameter: {path} {name}")
                parameters.append(Parameter("path", name, name))
            for name, kind in LS_QUERIES.get((method, path), {}).items():
                parameters.append(Parameter("query", name, kind))
            found[method, path] = Operation(
                method,
                "/langsmith" + path,
                parameters,
                {},
                {},
                "docs/contracts/langsmith-compat.md:"
                + str(markdown[: match.start()].count(chr(10)) + 1),
                public=path in ("/info", "/attachments/{token}"),
                p2=any(fragment in path for fragment in P2_FRAGMENTS)
                or (method == "DELETE" and path == "/runs/{run_id}")
                or path == "/datasets/{dataset_id}/runs",
            )
    missing = LS_QUERIES.keys() - found.keys()
    if missing:
        raise ValueError(f"query overlay no longer names documented routes: {sorted(missing)}")
    return list(found.values())


def inventory() -> list[Operation]:
    document = yaml.safe_load(OPENAPI.read_text())
    return sorted(native(document) + compat(COMPAT.read_text()), key=lambda op: op.label)


def sample(schema: dict[str, Any], ids: dict[str, Any], name: str = "") -> Any:
    """A minimal schema-valid request; semantic constraints use explicit recipes."""
    document = yaml.safe_load(OPENAPI.read_text())
    return _sample(schema, ids, document, name)


def _sample(schema: dict[str, Any], ids: dict[str, Any], doc: dict[str, Any], name: str) -> Any:
    if name in ids:
        return ids[name]
    schema = resolve(schema, doc)
    for union in ("oneOf", "anyOf"):
        if union in schema:
            schema = {**schema, **resolve(schema[union][0], doc)}
    if "enum" in schema:
        return schema["enum"][0]
    kind = schema.get("type")
    if isinstance(kind, list):
        kind = next(k for k in kind if k != "null")
    if kind == "object" or "properties" in schema:
        return {
            key: _sample(schema.get("properties", {}).get(key, {}), ids, doc, key)
            for key in schema.get("required", [])
        }
    if kind == "array":
        return [
            _sample(schema["items"], ids, doc, name.removesuffix("s"))
            for _ in range(max(1, schema.get("minItems", 0)))
        ]
    if kind in ("integer", "number"):
        return schema.get("minimum", 1)
    if kind == "boolean":
        return False
    if schema.get("format") == "uuid":
        return ids["run_id"]
    if schema.get("format") == "date-time":
        return ids["as_of"]
    return "security-probe"
