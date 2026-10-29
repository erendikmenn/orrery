"""LIM-011 exact nesting boundaries on release servers, with persistent readback."""

import json
import sys
from collections.abc import Iterator

import pytest

from security.stack import Stack, uid
from security.test_limits import run_body


@pytest.fixture(scope="module")
def depth_stack(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("release-only depth classification: just security limits")
    service = Stack(port_offset=30, binary="release")
    original = sys.getrecursionlimit()
    sys.setrecursionlimit(10000)
    try:
        service.start()
        yield service
    finally:
        service.close()
        sys.setrecursionlimit(original)


@pytest.mark.parametrize("surface", ["runs", "feedback", "examples"])
def test_lim011_depth_1000_readback_and_1001_rejection(depth_stack: Stack, surface: str) -> None:
    stack = depth_stack
    tenant = stack.tenants[0]
    for depth in (1000, 1001):
        identifier = uid()
        if surface == "runs":
            body = run_body()
            identifier = body["id"]
            field, expected = "inputs", 202
        elif surface == "feedback":
            body = {"id": identifier, "run_id": tenant.ids["run_id"], "key": "depth"}
            field, expected = "value", 200
        else:
            body = {"id": identifier, "dataset_id": tenant.ids["dataset_id"]}
            field, expected = "inputs", 200
        body[field] = "DEEP"
        content = (
            json.dumps(body)
            .replace('"DEEP"', '{"k":' * (depth - 1) + "0" + "}" * (depth - 1))
            .encode()
        )
        before = stack.snapshot() if depth > 1000 else None
        response = stack.request(
            tenant,
            "POST",
            "/langsmith/" + surface,
            content=content,
            headers={"content-type": "application/json"},
        )
        assert stack.http.get(stack.endpoint + "/healthz").status_code == 200
        if depth > 1000:
            assert response.status_code == 422
            assert before == stack.snapshot()
        else:
            assert response.status_code == expected
            path = (
                f"/api/v1/feedback/{identifier}"
                if surface == "feedback"
                else f"/langsmith/{surface}/{identifier}"
            )
            read = stack.request(tenant, "GET", path)
            assert read.status_code == 200
            value = read.json()[field]
            for _ in range(depth - 1):
                assert isinstance(value, dict)
                assert list(value) == ["k"]
                value = value["k"]
            assert value == 0
