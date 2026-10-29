"""Contract-wide refusal checks, including writes without path identifiers."""

import re

import pytest

from security.contracts import Operation, inventory
from security.stack import Stack, uid
from security.test_isolation import OPERATIONS, body_for, build


def test_revoked_expired_and_missing_keys_cannot_use_any_implemented_operation(
    stack: Stack,
) -> None:
    tenant = stack.tenants[0]
    before = stack.snapshot()
    failures = []
    for operation in OPERATIONS:
        if operation.parameters:
            path, body = build(operation, operation.parameters[0], tenant, False)
        else:
            path, body = operation.path, body_for(operation, tenant.ids)
        for credential in ("revoked", "expired", "none"):
            response = stack.request(tenant, operation.method, path, body=body, key=credential)
            if response.status_code != 401:
                failures.append((operation.label, credential, response.status_code))
    assert before == stack.snapshot()
    assert not failures, failures


P2 = [op for op in inventory() if op.p2]


@pytest.mark.parametrize(
    "operation",
    [
        pytest.param(
            op,
            id=op.label,
            marks=pytest.mark.xfail(
                strict=True,
                reason="B3-F003 / D7: feedback tokens GET is parsed as a UUID; expires 2026-11-28",
            ),
        )
        if op.label == "GET /langsmith/feedback/tokens"
        else pytest.param(op, id=op.label)
        for op in P2
    ],
)
def test_documented_p2_routes_return_501_detail_without_store_effects(
    stack: Stack,
    operation: Operation,
) -> None:
    tenant = stack.tenants[0]
    before = stack.snapshot()
    path = re.sub(r"\{[^}]+\}", lambda _: uid(), operation.path)
    response = stack.request(
        tenant, operation.method, path, body={} if operation.method != "GET" else None
    )
    assert before == stack.snapshot()
    assert response.status_code == 501, operation.label
    assert isinstance(response.json()["detail"], str)


def test_store_oracle_observes_each_persistence_layer(stack: Stack) -> None:
    tenant = stack.tenants[0]
    before = stack.snapshot()
    stack.create(tenant, "/api/v1/datasets", {"name": "oracle-witness-" + uid()})
    response = stack.multipart(
        tenant,
        "/langsmith/runs/multipart",
        [
            (
                "patch." + tenant.ids["run_id"],
                (
                    '{"trace_id":"' + tenant.ids["trace_id"] + '","outputs":{"oracle":"witness"}}'
                ).encode(),
                "application/json",
            ),
            (
                "attachment." + tenant.ids["run_id"] + ".oracle-witness",
                b"oracle-witness",
                "text/plain",
            ),
        ],
    )
    assert response.status_code == 202
    after = stack.snapshot()
    changes = {key for key in before.keys() | after.keys() if before.get(key) != after.get(key)}
    assert any(key.startswith("pg:") for key in changes)
    assert any(key.startswith("ch:") for key in changes)
    assert any(key.startswith("blob:") for key in changes)
