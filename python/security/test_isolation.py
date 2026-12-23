"""X6: independently generated paths/queries and persisted no-write oracles."""

from __future__ import annotations

import json
from typing import Any
from urllib.parse import quote, urlencode

import pytest

from security.contracts import Operation, Parameter, inventory, sample
from security.stack import Stack, Tenant, timestamp, uid

OPERATIONS = [op for op in inventory() if not op.public and not op.p2]
CASES = [(op, param) for op in OPERATIONS for param in op.parameters]


def test_four_workspace_fixture_and_store_oracle(stack: Stack) -> None:
    assert [tenant.label for tenant in stack.tenants] == ["A1", "A2", "B1", "B2"]
    assert len({tenant.ids["organization_id"] for tenant in stack.tenants}) == 2
    assert stack.snapshot() == stack.snapshot()


def body_for(op: Operation, ids: dict[str, Any]) -> Any:
    """Valid bodies keep validation errors from masquerading as isolation."""
    path = op.path
    if op.method in ("GET", "DELETE"):
        return None
    if path.endswith(("/cancel", "/retry")):
        return None
    if path.endswith("/tags/{tag}"):
        return {"version": 1}
    if path.endswith("/tags"):
        return {"as_of": ids["as_of"], "tag": ids["tag"]}
    if "/worker/jobs/" in path:
        return {"worker_id": "security", "attempt": 1, "error": "probe"}
    if path.endswith("/backfill"):
        return {"start_time": timestamp(-120), "end_time": timestamp(-1)}
    if path.endswith("/from-runs"):
        return {"runs": [{"run_id": ids["run_id"], "trace_id": ids["trace_id"]}]}
    if path.endswith("/replays"):
        return {"trace_id": ids["trace_id"], "run_id": ids["run_id"], "inputs": {"q": "probe"}}
    if path.endswith("/submit"):
        return {"status": "skipped"}
    if path.endswith("/items/next"):
        return {}
    if path.endswith("/items"):
        return {"run_ids": [ids["run_id"]]}
    if "/annotation-queues/" in path and path.endswith("/runs/by-key"):
        return [
            {"run_id": ids["run_id"], "session_id": ids["project_id"], "start_time": timestamp(-60)}
        ]
    if "/annotation-queues/" in path and path.endswith("/runs"):
        return [ids["run_id"]]
    if path.endswith("/examples"):
        return {"examples": [{"inputs": {"security": "probe"}}]}
    if path.endswith("/threads/query"):
        return {"time_range": {"from": timestamp(-120), "to": timestamp()}}
    if "/feedback-configs/" in path:
        return {"config": {"type": "continuous", "min": 0, "max": 1}}
    if path.endswith("/test"):
        return {"through_worker": True, "max_tokens": 1}
    if path.endswith("/redaction-policy"):
        return {"keep_keys": [], "drop_keys": []}
    if "/evaluators/" in path and op.method == "PUT":
        return {
            "name": "probe",
            "kind": "code",
            "feedback_keys": ["quality"],
            "config": {"source": "def evaluate(run, example): return {'score': 0}"},
        }
    if "/evaluator-rules/" in path and op.method == "PUT":
        return {
            "name": "probe",
            "target_kind": "project",
            "project_id": ids["project_id"],
            "evaluator_id": ids["evaluator_id"],
            "enabled": False,
        }
    if op.method in ("PATCH", "PUT"):
        if "/feedback/" in path:
            return {"score": 0}
        if "/examples/" in path:
            return {"inputs": {"changed": True}}
        if "/runs/" in path:
            return {"outputs": {"changed": True}, "trace_id": ids["trace_id"]}
        return {"name": "security-changed"}
    return sample(op.body, ids) if op.body else {}


def build(op: Operation, parameter: Parameter, victim: Tenant, absent: bool) -> tuple[str, Any]:
    ids = dict(victim.ids)
    # Keep all the other parent/resource ids identical between both arms. This
    # isolates each parameter instead of replacing every id at once.
    value: Any = ids[parameter.resource]
    if absent:
        value = 999999 if parameter.resource in ("revision", "version", "index") else uid()
        if parameter.resource == "as_of":
            value = "2000-01-01T00:00:00Z"
    path = op.path
    for name, original in ids.items():
        replacement = value if parameter.location == "path" and parameter.name == name else original
        path = path.replace("{" + name + "}", quote(str(replacement), safe=""))
    query = {name: sample(schema, ids, name) for name, schema in op.query.items()}
    if op.path.endswith("/stats"):
        query.update({"from": timestamp(-120), "to": timestamp(), "interval": "1h"})
    if op.path == "/api/v1/feedback" and parameter.name in ("thread_id", "key"):
        query["project_id"] = ids["project_id"]
    if op.path.endswith("/version"):
        query["as_of" if parameter.name == "as_of" else "tag"] = ids[
            "as_of" if parameter.name == "as_of" else "tag"
        ]
    if op.path == "/langsmith/examples" and parameter.name == "as_of":
        query["dataset"] = ids["dataset_id"]
    if parameter.location == "query":
        query[parameter.name] = value
    if query:
        path += "?" + urlencode(query)
    return path, body_for(op, ids)


def comparable(response: Any) -> tuple[int, bytes, dict[str, str]]:
    # Date is server wall time, not resource existence. x-request-id is fixed
    # by the client. Every other header, including length/cache/vary, is compared.
    return (
        response.status_code,
        response.content,
        {name: value for name, value in response.headers.items() if name != "date"},
    )


@pytest.mark.parametrize(
    ("op", "parameter"), CASES, ids=[f"{op.label}:{p.location}:{p.name}" for op, p in CASES]
)
def test_foreign_and_absent_resources_are_indistinguishable(
    stack: Stack,
    op: Operation,
    parameter: Parameter,
) -> None:
    if op.method == "PUT" and op.path == "/api/v1/feedback-configs/{feedback_key}":
        # PUT is an upsert. A key used in B must remain creatable in A; this
        # documented exception checks the victim, not a forbidden global write.
        for victim in stack.tenants:
            path, body = build(op, parameter, victim, False)
            for caller in stack.tenants:
                if caller is victim:
                    continue
                victim_before = stack.snapshot(victim.ids["workspace_id"])
                for credential in ("valid", "revoked", "expired"):
                    response = stack.request(caller, "PUT", path, key=credential, body=body)
                    assert response.status_code == (200 if credential == "valid" else 401)
                assert victim_before == stack.snapshot(victim.ids["workspace_id"])
                assert stack.request(caller, "DELETE", path).status_code == 204
        return
    failures = []
    before = stack.snapshot() if op.method != "GET" else None
    for victim in stack.tenants:
        existing, body = build(op, parameter, victim, False)
        missing, _ = build(op, parameter, victim, True)
        for caller in stack.tenants:
            if caller is victim:
                continue
            for credential in ("valid", "revoked", "expired"):
                real = stack.request(caller, op.method, existing, key=credential, body=body)
                absent = stack.request(caller, op.method, missing, key=credential, body=body)
                expected = (
                    (401,)
                    if credential != "valid" or "/worker/jobs/" in op.path
                    else ((200, 404) if op.method == "GET" else (200, 202, 204, 404))
                )
                if real.status_code not in expected or (
                    op.method == "GET" and comparable(real) != comparable(absent)
                ):
                    failures.append(
                        {
                            "caller": caller.label,
                            "victim": victim.label,
                            "credential": credential,
                            "status": real.status_code,
                            "absent_status": absent.status_code,
                            "equal": comparable(real) == comparable(absent),
                            "body_equal": real.content == absent.content,
                            "headers_differ": [
                                h
                                for h in set(real.headers) | set(absent.headers)
                                if h != "date" and real.headers.get(h) != absent.headers.get(h)
                            ],
                        }
                    )
    if before is not None:
        after = stack.snapshot()
        assert before == after, f"persisted mutation: {op.label} {parameter.name}"
    assert not failures, json.dumps(failures)
