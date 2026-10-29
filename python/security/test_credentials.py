"""API-key lifecycle, worker boundaries and lease-bound job authority (SEC §3)."""

from __future__ import annotations

import json
import time
from typing import Any

import pytest

from security.stack import Stack, Tenant, protected, uid
from security.test_isolation import OPERATIONS, body_for, build


def new_job(stack: Stack, tenant: Tenant, grants: dict[str, Any] | None = None) -> str:
    identifier = uid()
    workspace = tenant.ids["workspace_id"]
    tenant.ids["job_kind"] = "security_" + uid().replace("-", "")
    # Inputs here are fixture-owned UUIDs and dictionaries, never request text.
    encoded = json.dumps(grants or {}).replace("'", "''")
    stack.sql(
        "INSERT INTO jobs (id,workspace_id,kind,idempotency_key,fairness_key,grants) VALUES "
        f"('{identifier}','{workspace}','{tenant.ids['job_kind']}','{identifier}',"
        f"'{workspace}','{encoded}')"
    )
    return identifier


def lease(stack: Stack, tenant: Tenant) -> dict[str, Any]:
    response = stack.request(
        tenant,
        "POST",
        "/api/v1/worker/jobs/lease",
        key="worker",
        body={
            "worker_id": "security",
            "kinds": [tenant.ids["job_kind"]],
            "max_jobs": 1,
            "wait_seconds": 0,
            "lease_seconds": 600,
        },
    )
    assert response.status_code == 200
    [leased] = protected(response.json())["jobs"]
    return dict(leased)


def test_api_key_revocation_expiry_and_workspace_selection(stack: Stack) -> None:
    for tenant in stack.tenants:
        for key in ("revoked", "expired", "none"):
            for route in ("/api/v1/projects", "/langsmith/sessions"):
                assert stack.request(tenant, "GET", route, key=key).status_code == 401
        for other in stack.tenants:
            if tenant is other:
                continue
            for path, header in (
                ("/api/v1/projects", "X-Workspace-Id"),
                ("/langsmith/sessions", "X-Tenant-Id"),
            ):
                before = stack.snapshot()
                response = stack.request(
                    tenant, "GET", path, headers={header: other.ids["workspace_id"]}
                )
                assert response.status_code == 403
                assert before == stack.snapshot()
        for path, header, expected in (
            ("/api/v1/projects", "X-Workspace-Id", 400),
            ("/langsmith/sessions", "X-Tenant-Id", 403),
        ):
            assert (
                stack.request(tenant, "GET", path, headers={header: "not-a-uuid"}).status_code
                == expected
            )
    tenant = stack.tenants[0]
    created = stack.create(tenant, "/api/v1/api-keys", {"name": "security-revoke"})
    tenant.keys["lifecycle"] = created["key"]
    assert stack.request(tenant, "GET", "/api/v1/projects", key="lifecycle").status_code == 200
    response = stack.request(tenant, "DELETE", "/api/v1/api-keys/" + created["id"])
    assert response.status_code == 204
    assert stack.request(tenant, "GET", "/api/v1/projects", key="lifecycle").status_code == 401


def test_worker_and_ungranted_job_tokens_are_rejected_on_every_contract_operation(
    stack: Stack,
) -> None:
    tenant = stack.tenants[0]
    token = stack.admin("create-worker-token", "--name", "security-scope")
    tenant.keys["worker"] = token["token"]
    new_job(stack, tenant)
    leased = lease(stack, tenant)
    tenant.keys["job"] = leased["job_key"]
    before = stack.snapshot()
    failures = []
    for op in OPERATIONS:
        if op.parameters:
            path, body = build(op, op.parameters[0], tenant, False)
        else:
            path, body = op.path, body_for(op, tenant.ids)
        if "/worker/jobs/" in path:
            # API keys and job keys cannot lease or report work.
            for key in ("valid", "job"):
                response = stack.request(tenant, op.method, path, key=key, body=body)
                if response.status_code != 401:
                    failures.append((op.label, key, response.status_code))
        else:
            for key, expected in (("worker", 401), ("job", 403)):
                response = stack.request(tenant, op.method, path, key=key, body=body)
                if response.status_code != expected:
                    failures.append((op.label, key, response.status_code))
    assert before == stack.snapshot()
    stack.admin("revoke-worker-token", "--id", token["id"])
    deadline = time.monotonic() + 10.5
    while True:
        response = stack.request(
            tenant,
            "POST",
            "/api/v1/worker/jobs/lease",
            key="worker",
            body={"worker_id": "security", "kinds": [tenant.ids["job_kind"]], "wait_seconds": 0},
        )
        if response.status_code == 401:
            break
        assert time.monotonic() < deadline, "revoked worker survived the 10s cache TTL"
        time.sleep(0.05)
    # Cancel so the suite leaves no leased job that could change later snapshots.
    stack.request(tenant, "POST", f"/api/v1/jobs/{leased['id']}/cancel")
    assert not failures, failures


@pytest.mark.parametrize("end", ["complete", "fail", "cancel", "expire", "re_lease"])
def test_job_keys_end_with_the_lease_and_stale_reports_have_no_effect(
    stack: Stack, end: str
) -> None:
    tenant = stack.tenants[0]
    tenant.keys["worker"] = stack.admin("create-worker-token", "--name", "security-fencing")[
        "token"
    ]
    identifier = new_job(stack, tenant, {"runs": [tenant.ids["run_id"]]})
    leased = lease(stack, tenant)
    assert leased["id"] == identifier
    tenant.keys["job"] = leased["job_key"]
    target = f"/api/v1/runs/{tenant.ids['run_id']}"
    assert stack.request(tenant, "GET", target, key="job").status_code == 200
    before = stack.snapshot()
    foreign = stack.request(
        tenant, "GET", f"/api/v1/runs/{stack.tenants[2].ids['run_id']}", key="job"
    )
    assert foreign.status_code == 403
    for action in ("heartbeat", "complete", "fail"):
        response = stack.request(
            tenant,
            "POST",
            f"/api/v1/worker/jobs/{identifier}/{action}",
            key="worker",
            body={
                "worker_id": "other-worker",
                "attempt": 1,
                "error": "test",
                "result": {},
                "retryable": False,
            },
        )
        assert response.status_code == 409
    assert before == stack.snapshot()
    if end in ("complete", "fail"):
        response = stack.request(
            tenant,
            "POST",
            f"/api/v1/worker/jobs/{identifier}/{end}",
            key="worker",
            body={
                "worker_id": "security",
                "attempt": 1,
                "error": "test",
                "retryable": False,
                "result": {},
            },
        )
        assert response.status_code == 200
    elif end == "cancel":
        assert stack.request(tenant, "POST", f"/api/v1/jobs/{identifier}/cancel").status_code == 200
    else:
        stack.sql(f"UPDATE jobs SET locked_until=now()-interval '1 second' WHERE id='{identifier}'")
        assert stack.request(tenant, "GET", target, key="job").status_code == 401
        if end == "re_lease":
            # The production reaper must make this exact job eligible again.
            deadline = time.monotonic() + 15
            while (
                stack.sql(
                    f"SELECT (status='queued' AND run_after <= now())::text "
                    f"FROM jobs WHERE id='{identifier}'"
                )
                != "true"
            ):
                assert time.monotonic() < deadline, "expired lease was not reaped"
                time.sleep(0.1)
            replacement = lease(stack, tenant)
            assert replacement["id"] == identifier
            assert replacement["attempts"] == 2
        else:
            stack.request(tenant, "POST", f"/api/v1/jobs/{identifier}/cancel")
    assert stack.request(tenant, "GET", target, key="job").status_code == 401
    before = stack.snapshot()
    for action in ("heartbeat", "complete", "fail"):
        response = stack.request(
            tenant,
            "POST",
            f"/api/v1/worker/jobs/{identifier}/{action}",
            key="worker",
            body={
                "worker_id": "security",
                "attempt": 1,
                "error": "test",
                "result": {},
                "retryable": False,
            },
        )
        assert response.status_code == 409
    assert before == stack.snapshot()
    if end == "re_lease":
        stack.request(tenant, "POST", f"/api/v1/jobs/{identifier}/cancel")
