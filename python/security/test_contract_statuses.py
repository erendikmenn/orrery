"""FAM-001/002: documented statuses, driven per operation and validated strictly.

Each /api/v1 operation is driven into the situations a generator can build from
the contract alone: bad credentials, an absent id, an unreadable body, a read of
seeded data. Every answer must be declared for its operation and validate with
no undeclared property. `RESIDUAL` names what needs a scenario of its own, and
the completeness test keeps that list exact: a new documented pair fails until
it is driven or listed, and a listed pair that is now driven fails as well.
"""

from __future__ import annotations

from typing import Any

import httpx
import jsonschema  # type: ignore[import-untyped]
import pytest

from security.contract_schema import DOCUMENT, declared, validate_answer
from security.contracts import Operation, inventory
from security.stack import Stack, Tenant, uid
from security.test_isolation import body_for, build

NATIVE = [op for op in inventory() if op.path.startswith("/api/v1/")]
LANGSMITH = [op for op in inventory() if op.path.startswith("/langsmith/") and not op.public]


def key_of(op: Operation) -> str:
    return "worker" if "/worker/jobs/" in op.path else "valid"


def concrete(op: Operation, tenant: Tenant, *, absent: bool = False) -> tuple[str, Any]:
    if op.parameters:
        return build(op, op.parameters[0], tenant, absent)
    return op.path, body_for(op, tenant.ids)


def worker_ready(stack: Stack, tenant: Tenant) -> None:
    if "worker" not in tenant.keys:
        tenant.keys["worker"] = stack.admin("create-worker-token", "--name", "statuses")["token"]


def drive(stack: Stack, op: Operation, situation: str) -> httpx.Response:
    tenant = stack.tenants[1]
    worker_ready(stack, tenant)
    if situation == "401":
        path, body = concrete(op, tenant)
        return stack.request(tenant, op.method, path, key="revoked", body=body)
    if situation == "404":
        path, body = concrete(op, tenant, absent=True)
        if path.endswith("/complete"):
            body = {**body, "result": {}}
        if path.endswith("/fail"):
            body = {**body, "retryable": False}
        return stack.request(tenant, op.method, path, key=key_of(op), body=body)
    if situation == "400":
        path, _ = concrete(op, tenant)
        if op.method in ("GET", "DELETE"):
            separator = "&" if "?" in path else "?"
            return stack.request(tenant, op.method, path + separator + "limit=0", key=key_of(op))
        return stack.request(
            tenant,
            op.method,
            path,
            key=key_of(op),
            content=b'{"unterminated',
            headers={"content-type": "application/json"},
        )
    path, body = concrete(op, tenant)
    return stack.request(tenant, op.method, path, key=key_of(op), body=body)


def situations() -> list[tuple[Operation, str]]:
    cases = []
    for op in NATIVE:
        documented = declared(op)
        cases.append((op, "401"))
        if "404" in documented and any(p.location == "path" for p in op.parameters):
            cases.append((op, "404"))
        if (
            "400" in documented
            and "/worker/llm/" not in op.path
            and (op.method not in ("GET", "DELETE") or has_limit(op))
        ):
            cases.append((op, "400"))
        if op.method == "GET" and "200" in documented:
            cases.append((op, "200"))
    return cases


def has_limit(op: Operation) -> bool:
    item = DOCUMENT["paths"][op.path.removeprefix("/api/v1")]
    get = item.get(op.method.lower(), {})
    return any("Limit" in str(raw) for raw in get.get("parameters", []))


CASES = situations()


def documented_pairs() -> set[tuple[str, str]]:
    return {(op.label, status) for op in NATIVE for status in declared(op)}


# Pairs the generator cannot build and every_response_matches_the_contract does
# not reach. Each names the state it needs, and its test where one was found.
PROXY = "POST /api/v1/worker/llm/chat/completions"
CREDENTIAL = "/api/v1/provider-credentials"
JOB_KEY = "needs a leased job key"
NO_MASTER_KEY = "needs a process without a master key"
TAKEN = "needs a taken name"
CORRUPT = "needs a stored blob that fails its integrity check"
RESIDUAL = {
    ("DELETE /api/v1/api-keys/{api_key_id}", "403"): "needs an admin key: key_roles.rs",
    ("DELETE /api/v1/feedback/{feedback_id}", "403"): JOB_KEY + ": worker.rs",
    (f"DELETE {CREDENTIAL}/{{credential_id}}", "409"): "needs a credential in use",
    ("GET /api/v1/evaluators/{evaluator_id}/revisions/{revision}", "403"): JOB_KEY,
    (f"PATCH {CREDENTIAL}/{{credential_id}}", "409"): TAKEN,
    (f"PATCH {CREDENTIAL}/{{credential_id}}", "422"): "needs an egress refusal: credentials.rs",
    (f"PATCH {CREDENTIAL}/{{credential_id}}", "503"): NO_MASTER_KEY,
    ("POST /api/v1/annotation-queues", "404"): "needs an absent dataset: test_api_fuzz.py",
    ("POST /api/v1/annotation-queues", "409"): TAKEN,
    ("POST /api/v1/api-keys", "403"): "needs a member key asking for admin: key_roles.rs",
    ("POST /api/v1/traces/delete", "403"): "needs a member key: trace_deletion.rs",
    ("POST /api/v1/traces/delete", "404"): "needs an unknown project: trace_deletion.rs",
    (
        "PUT /api/v1/workspaces/{workspace_id}/redaction-policy",
        "403",
    ): "needs a member key: redaction_policy.rs",
    ("POST /api/v1/experiments", "409"): TAKEN + ": experiments.rs",
    ("POST /api/v1/model-prices", "409"): "needs 500 rows: test_limit_actions.py",
    (f"POST {CREDENTIAL}", "422"): "needs an egress refusal: credentials.rs",
    (f"POST {CREDENTIAL}", "503"): NO_MASTER_KEY,
    (f"POST {CREDENTIAL}/{{credential_id}}/test", "422"): "needs an egress refusal",
    (f"POST {CREDENTIAL}/{{credential_id}}/test", "429"): "needs a full provider budget",
    (f"POST {CREDENTIAL}/{{credential_id}}/test", "503"): NO_MASTER_KEY,
    (
        f"POST {CREDENTIAL}/{{credential_id}}/chat",
        "422",
    ): "needs another master key: credentials.rs",
    (f"POST {CREDENTIAL}/{{credential_id}}/chat", "503"): NO_MASTER_KEY + ": credentials.rs",
    ("POST /api/v1/runs/query", "429"): "needs a full read budget",
    (PROXY, "400"): JOB_KEY,
    (PROXY, "404"): JOB_KEY,
    (PROXY, "413"): JOB_KEY + ": test_limit_proxy.py",
    (PROXY, "422"): JOB_KEY + ": credentials.rs",
    (PROXY, "429"): JOB_KEY,
    (PROXY, "502"): JOB_KEY + ": test_limit_proxy.py",
    (PROXY, "503"): JOB_KEY,
    (PROXY, "504"): JOB_KEY + ": test_limit_proxy.py",
    ("POST /api/v1/workspaces", "403"): "needs an API key outside local mode",
    ("GET /api/v1/runs/{run_id}/payloads/{field}", "502"): CORRUPT + ": blob_corrupt.rs",
    ("GET /api/v1/runs/{run_id}/attachments/{name}", "502"): CORRUPT + ": blob_corrupt.rs",
    (
        "GET /api/v1/datasets/{dataset_id}/examples/{example_id}/attachments/{name}",
        "502",
    ): CORRUPT,
    ("PUT /api/v1/annotation-queues/{queue_id}", "409"): TAKEN,
    ("PUT /api/v1/evaluators/{evaluator_id}", "409"): TAKEN,
}


# REFUSALS_ANSWERED of crates/orrery-api/tests/openapi.rs.
SCENARIO_REFUSALS = {
    ("GET /api/v1/projects/{project_id}/stats", "400"),
    ("POST /api/v1/evaluator-rules", "404"),
    ("POST /api/v1/evaluators", "404"),
    ("POST /api/v1/evaluators/test", "404"),
    ("POST /api/v1/experiments", "404"),
    ("POST /api/v1/experiments/compare", "404"),
    ("POST /api/v1/feedback", "404"),
    ("POST /api/v1/replays", "404"),
    (PROXY, "403"),
}


def test_fam001_every_documented_status_is_driven_or_named_with_what_it_needs() -> None:
    documented = documented_pairs()
    generated = {(op.label, status) for op, status in CASES}
    # crates/orrery-api/tests/openapi.rs asserts it answered these in a real scenario.
    scenario = {pair for pair in documented if pair[1].startswith("2") or pair[1] == "409"}
    scenario |= SCENARIO_REFUSALS
    assert documented - generated - (scenario - set(RESIDUAL)) == set(RESIDUAL)


@pytest.mark.parametrize(
    ("op", "situation"), CASES, ids=[f"{op.label}:{status}" for op, status in CASES]
)
def test_fam001_each_operation_answers_this_status_with_a_strict_body(
    stack: Stack, op: Operation, situation: str
) -> None:
    response = drive(stack, op, situation)
    assert response.status_code == int(situation), (op.label, response.text[:300])
    validate_answer(op, response)


def detail(response: httpx.Response) -> None:
    assert isinstance(response.json()["detail"], str), response.text[:200]


# The OTLP mount answers in OTLP's own shape; test_wire_grammar.py covers it.
LS_ROUTES = [op for op in LANGSMITH if not op.p2 and "/otel/" not in op.path]
SERVED = {(op.method, op.path) for op in inventory() if op.path.startswith("/langsmith/")}


def ls_path(op: Operation, tenant: Tenant) -> str:
    ids = {**tenant.ids}
    path = op.path
    for name, value in ids.items():
        path = path.replace("{" + name + "}", str(value))
    return path


@pytest.mark.parametrize("op", LS_ROUTES, ids=[op.label for op in LS_ROUTES])
def test_fam002_a_bad_key_is_401_in_the_detail_shape(stack: Stack, op: Operation) -> None:
    tenant = stack.tenants[1]
    response = stack.request(
        tenant,
        op.method,
        ls_path(op, tenant),
        key="revoked",
        body=None if op.method == "GET" else {},
    )
    assert response.status_code == 401, (op.label, response.text[:200])
    detail(response)


GET_BY_ID = [
    op
    for op in LS_ROUTES
    if op.method == "GET" and any(p.location == "path" for p in op.parameters)
]


@pytest.mark.parametrize("op", GET_BY_ID, ids=[op.label for op in GET_BY_ID])
def test_fam002_an_absent_id_is_404_in_the_detail_shape(stack: Stack, op: Operation) -> None:
    tenant = stack.tenants[1]
    path = op.path
    for parameter in op.parameters:
        path = path.replace("{" + parameter.name + "}", uid())
    if path.endswith("/version"):
        path += "?tag=latest"
    response = stack.request(tenant, "GET", path)
    assert response.status_code == 404, (op.label, response.status_code, response.text[:200])
    detail(response)


WRITES = [op for op in LS_ROUTES if op.method in ("POST", "PATCH", "PUT")]


@pytest.mark.parametrize("op", WRITES, ids=[op.label for op in WRITES])
def test_fam002_an_unreadable_body_is_refused_in_the_detail_shape(
    stack: Stack, op: Operation
) -> None:
    tenant = stack.tenants[1]
    response = stack.request(
        tenant,
        op.method,
        ls_path(op, tenant),
        content=b'{"unterminated',
        headers={"content-type": "application/json"},
    )
    assert response.status_code in (400, 404, 415, 422), (op.label, response.status_code)
    detail(response)


UNSERVED = sorted(
    {
        (method, op.path)
        for op in LS_ROUTES
        for method in ("GET", "POST", "PUT", "PATCH", "DELETE")
        if (method, op.path) not in SERVED
    }
)


@pytest.mark.parametrize(("method", "path"), UNSERVED, ids=[f"{m} {p}" for m, p in UNSERVED])
def test_fam002_an_unimplemented_method_is_501_with_a_detail(
    stack: Stack, method: str, path: str
) -> None:
    tenant = stack.tenants[1]
    concrete_path = path
    for name, value in tenant.ids.items():
        concrete_path = concrete_path.replace("{" + name + "}", str(value))
    before = stack.snapshot()
    response = stack.request(tenant, method, concrete_path, body=None if method == "GET" else {})
    assert before == stack.snapshot()
    assert response.status_code == 501, (method, path, response.status_code, response.text[:120])
    detail(response)


def test_fam001_the_validator_refuses_undeclared_statuses_and_properties() -> None:
    [op] = [item for item in NATIVE if item.label == "GET /api/v1/workspaces/{workspace_id}"]
    good = {
        "id": uid(),
        "organization_id": uid(),
        "name": "w",
        "created_at": "2026-11-06T00:00:00Z",
    }
    json_type = {"content-type": "application/json"}
    validate_answer(op, httpx.Response(200, headers=json_type, json=good))
    with pytest.raises(jsonschema.ValidationError):
        validate_answer(op, httpx.Response(200, headers=json_type, json={**good, "extra": 1}))
    with pytest.raises(AssertionError):
        validate_answer(op, httpx.Response(418, headers=json_type, json={}))
