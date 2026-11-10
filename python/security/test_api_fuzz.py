"""API-019: schema-driven random requests to every /api/v1 operation.

Bodies, query parameters and path ids are drawn from the operation's own schema
and then damaged at random. A case is one seed and one operation, so a failure
repeats from its id alone. The oracle is the contract: never a 5xx, only
declared or conventional statuses, and a body that validates strictly.
"""

from __future__ import annotations

import json
import os
import random
import string
from collections.abc import Iterator
from typing import Any
from urllib.parse import quote, urlencode

import pytest

from security.contract_schema import DOCUMENT, validate_answer
from security.contracts import Operation, inventory, resolve
from security.stack import Stack, Tenant, uid

OPERATIONS = [op for op in inventory() if op.path.startswith("/api/v1/")]
SEEDS = range(int(os.environ.get("ORRERY_FUZZ_SEEDS", "5")))
TEXTS = [
    "",
    " ",
    "a",
    "é",
    "\u0000",
    "'; DROP TABLE runs; --",
    "../../etc",
    "x" * 5000,
    "%s",
    "{{x}}",
]
NUMBERS = [0, 1, -1, 2**31, 2**63, -(2**63), 1.5, 1e308]
LEASE = "POST /api/v1/worker/jobs/lease"
# (job id, worker id, attempt) of every job a random lease took. A lease left to
# expire is requeued by the reaper on its own clock, which would write the jobs
# table during a later test that asserts its request wrote nothing.
LEASED: list[tuple[str, str, int]] = []


def generate(schema: dict[str, Any], rng: random.Random, depth: int = 0) -> Any:
    """A value of ``schema``, or an arbitrary one once it nests too deep."""
    schema = resolve(schema, DOCUMENT)
    for union in ("oneOf", "anyOf"):
        if union in schema:
            return generate(rng.choice(schema[union]), rng, depth)
    if "allOf" in schema:
        merged: dict[str, Any] = {}
        for part in schema["allOf"]:
            value = generate(part, rng, depth)
            if isinstance(value, dict):
                merged.update(value)
        return merged
    if "const" in schema:
        return schema["const"]
    if "enum" in schema:
        return rng.choice(schema["enum"])
    kind = schema.get("type", "object")
    if isinstance(kind, list):
        kind = rng.choice(kind)
    if depth > 6:
        return None
    if kind == "object":
        properties = schema.get("properties", {})
        required = schema.get("required", [])
        result = {key: generate(properties.get(key, {}), rng, depth + 1) for key in required}
        for key, value in properties.items():
            if key not in result and rng.random() < 0.3:
                result[key] = generate(value, rng, depth + 1)
        return result
    if kind == "array":
        size = max(schema.get("minItems", 0), rng.randint(0, 3))
        return [generate(schema.get("items", {}), rng, depth + 1) for _ in range(size)]
    if kind == "integer":
        low, high = schema.get("minimum", 0), schema.get("maximum", 100)
        return rng.randint(int(low), int(min(high, low + 1000)))
    if kind == "number":
        return rng.uniform(schema.get("minimum", 0), min(schema.get("maximum", 100), 1000))
    if kind == "boolean":
        return rng.random() < 0.5
    if kind == "null":
        return None
    if schema.get("format") == "uuid":
        return uid()
    if schema.get("format") == "date-time":
        return "2026-11-06T00:00:00Z"
    length = rng.randint(schema.get("minLength", 1), min(schema.get("maxLength", 12), 12))
    return "".join(rng.choice(string.ascii_lowercase) for _ in range(length))


def damage(value: Any, rng: random.Random) -> Any:
    """One wrong type, missing key, extra key or hostile scalar somewhere in ``value``."""
    if isinstance(value, dict) and value:
        key = rng.choice(list(value))
        choice = rng.random()
        if choice < 0.25:
            return {k: v for k, v in value.items() if k != key}
        if choice < 0.4:
            return {**value, rng.choice(TEXTS) or "extra": rng.choice(TEXTS)}
        return {**value, key: damage(value[key], rng)}
    if isinstance(value, list) and value:
        index = rng.randrange(len(value))
        return [damage(item, rng) if i == index else item for i, item in enumerate(value)]
    return rng.choice([*TEXTS, *NUMBERS, None, True, [], {}, [[]], {"k": None}])


def request_for(op: Operation, tenant: Tenant, rng: random.Random) -> tuple[str, Any, bytes | None]:
    """The path, the JSON body and, at times, raw bytes in its place."""
    path = op.path
    for name, value in tenant.ids.items():
        # DELETE only ever names an absent id: the fixture stays usable.
        known = op.method != "DELETE" and rng.random() < 0.7
        replacement = value if known else rng.choice([uid(), "not-an-id", "0", "%00", "é"])
        path = path.replace("{" + name + "}", quote(str(replacement), safe=""))
    item = DOCUMENT["paths"][op.path.removeprefix("/api/v1")]
    definition = item[op.method.lower()]
    query = {}
    for raw in item.get("parameters", []) + definition.get("parameters", []):
        parameter = resolve(raw, DOCUMENT)
        if parameter["in"] != "query":
            continue
        if parameter.get("required") or rng.random() < 0.3:
            value = generate(parameter.get("schema", {}), rng)
            if rng.random() < 0.3:
                value = damage(value, rng)
            query[parameter["name"]] = (
                json.dumps(value) if isinstance(value, (dict, list)) else value
            )
    if query:
        path += "?" + urlencode(query, doseq=True)
    content = resolve(definition.get("requestBody", {}), DOCUMENT).get("content", {})
    schema = content.get("application/json", {}).get("schema")
    if schema is None:
        return path, None, None
    choice = rng.random()
    if choice < 0.1:
        return path, None, rng.choice([b"", b"{", b"null", b"[]", b'"x"', b"\xff\xfe", b"0"])
    body = generate(schema, rng)
    return path, damage(body, rng) if choice < 0.7 else body, None


@pytest.fixture(scope="module")
def fuzzed(stack: Stack) -> Iterator[Tenant]:
    organization = stack.tenants[0].ids["organization_id"]
    tenant = stack.seed("FUZZ", organization)
    tenant.keys["worker"] = stack.admin("create-worker-token", "--name", "fuzz")["token"]
    yield tenant
    # Release what the random leases still hold, as a worker that stops does.
    for job_id, worker_id, attempt in LEASED:
        if stack.sql(f"SELECT status FROM jobs WHERE id='{job_id}'") != "leased":
            continue
        body = {"worker_id": worker_id, "attempt": attempt, "error": "fuzz", "retryable": True}
        response = stack.request(
            tenant, "POST", f"/api/v1/worker/jobs/{job_id}/fail", key="worker", body=body
        )
        assert response.status_code == 200, response.text[:300]


@pytest.mark.parametrize("seed", SEEDS)
@pytest.mark.parametrize("op", OPERATIONS, ids=[op.label for op in OPERATIONS])
def test_api019_random_requests_stay_inside_the_contract(
    stack: Stack, fuzzed: Tenant, op: Operation, seed: int
) -> None:
    rng = random.Random(f"{seed}:{op.label}")
    path, body, raw = request_for(op, fuzzed, rng)
    key = "worker" if "/worker/jobs/" in op.path else "valid"
    headers = {"content-type": "application/json"} if raw is not None else None
    response = stack.request(
        fuzzed, op.method, path, key=key, body=body, content=raw, headers=headers
    )
    assert response.status_code < 500 or response.status_code in (501, 503), (
        op.label,
        seed,
        response.status_code,
        response.text[:300],
    )
    validate_answer(op, response)
    if op.label == LEASE and response.status_code == 200 and isinstance(body, dict):
        for job in response.json()["jobs"]:
            LEASED.append((job["id"], body["worker_id"], job["attempts"]))


def test_api019_an_absent_default_dataset_answers_a_declared_status(
    stack: Stack, fuzzed: Tenant
) -> None:
    [op] = [item for item in OPERATIONS if item.label == "POST /api/v1/annotation-queues"]
    response = stack.request(
        fuzzed, "POST", op.path, body={"name": uid(), "default_dataset_id": uid()}
    )
    validate_answer(op, response)
