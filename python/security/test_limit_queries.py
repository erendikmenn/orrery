"""LIM-026..030/036 pagination and request scope boundaries, without store writes."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import Any
from urllib.parse import urlencode

import pytest
import yaml

from security.contracts import OPENAPI, resolve
from security.stack import Stack, timestamp, uid


class KnownLimitFailure(AssertionError):
    """Only a confirmed, precisely scoped status discrepancy can be expected."""


def known(request: pytest.FixtureRequest, finding: str) -> None:
    if datetime.now(UTC).date().isoformat() > "2026-11-28":
        raise pytest.UsageError(f"expired security finding: {finding}")
    request.node.add_marker(
        pytest.mark.xfail(
            strict=True,
            raises=KnownLimitFailure,
            reason=f"{finding}: documented upper limit is accepted; expires 2026-11-28",
        )
    )


def list_paths() -> list[str]:
    document = yaml.safe_load(OPENAPI.read_text())
    paths = []
    for path, operations in document["paths"].items():
        get = operations.get("get", {})
        if any(
            resolve(raw, document).get("name") == "limit"
            for raw in get.get("parameters", []) + operations.get("parameters", [])
        ):
            paths.append("/api/v1" + path)
    return paths


@pytest.mark.parametrize("path", list_paths())
@pytest.mark.parametrize(
    ("value", "expected"), [(1, 200), (200, 200), (0, 400), (201, 400), (-1, 400), ("abc", 400)]
)
def test_lim026_every_native_list_limit(
    stack: Stack, path: str, value: int | str, expected: int
) -> None:
    tenant = stack.tenants[0]
    path = path.format(**tenant.ids)
    before = stack.snapshot()
    response = stack.request(
        tenant,
        "GET",
        path
        + "?"
        + urlencode(
            {
                "limit": value,
                **({"run_id": tenant.ids["run_id"]} if path == "/api/v1/feedback" else {}),
            }
        ),
    )
    assert response.status_code == expected, (path, response.status_code, response.text[:200])
    assert before == stack.snapshot()


@pytest.mark.parametrize("limit", [0, 100, 101, 500])
def test_lim027_runs_query_caps_pages_instead_of_refusing_large_limits(
    stack: Stack, limit: int
) -> None:
    before = stack.snapshot()
    response = stack.request(
        stack.tenants[0],
        "POST",
        "/langsmith/runs/query",
        body={"session": [stack.tenants[0].ids["project_id"]], "limit": limit},
    )
    assert response.status_code == 200
    assert len(response.json()["runs"]) <= 100
    assert before == stack.snapshot()


@pytest.mark.parametrize(
    "path",
    [
        "/langsmith/sessions",
        "/langsmith/datasets",
        "/langsmith/examples",
        "/langsmith/datasets/{dataset_id}/versions",
    ],
)
@pytest.mark.parametrize(
    ("field", "value", "expected"),
    [
        ("limit", 1, 200),
        ("limit", 100, 200),
        ("limit", 101, 422),
        ("limit", -1, 422),
        ("offset", 1000000, 200),
        ("offset", 1000001, 422),
    ],
)
def test_lim028_compatibility_list_bounds(
    stack: Stack, path: str, field: str, value: int, expected: int, request: pytest.FixtureRequest
) -> None:
    finding = path == "/langsmith/sessions" and field == "offset" and value == 1000001
    if finding:
        known(request, "B3-F005 / LIM-028")
    tenant = stack.tenants[0]
    path = path.format(**tenant.ids)
    query: dict[str, Any] = {field: value}
    if path == "/langsmith/examples":
        query["dataset"] = tenant.ids["dataset_id"]
    before = stack.snapshot()
    response = stack.request(tenant, "GET", path + "?" + urlencode(query))
    assert before == stack.snapshot()
    if finding and response.status_code == 200 and response.json() == []:
        raise KnownLimitFailure("sessions accepted offset 1000001")
    assert response.status_code == expected, (
        path,
        field,
        value,
        response.status_code,
        response.text[:200],
    )
    assert before == stack.snapshot()


def test_lim029_feedback_pagination(stack: Stack) -> None:
    tenant = stack.tenants[0]
    for query, expected in (
        ({"limit": 100}, 200),
        ({"limit": 101}, 200),
        ({"offset": 1000000}, 200),
        ({"offset": 1000001}, 422),
    ):
        before = stack.snapshot()
        query["run"] = tenant.ids["run_id"]
        response = stack.request(tenant, "GET", "/langsmith/feedback?" + urlencode(query))
        assert response.status_code == expected
        if expected == 200:
            assert len(response.json()) <= 100
        assert before == stack.snapshot()


@pytest.mark.parametrize(
    ("surface", "field", "limit", "bad_status"),
    [
        ("/langsmith/runs/query", "session", 50, 400),
        ("/langsmith/runs/query", "id", 1000, 400),
        ("/api/v1/runs/query", "project_ids", 50, 400),
    ],
)
def test_lim030_query_scope_cardinalities(
    stack: Stack,
    surface: str,
    field: str,
    limit: int,
    bad_status: int,
    request: pytest.FixtureRequest,
) -> None:
    finding = surface == "/langsmith/runs/query" and field == "id"
    if finding:
        known(request, "B3-F006 / LIM-030")
    for count, expected in ((limit, 200), (limit + 1, bad_status)):
        body: dict[str, Any] = {field: [uid() for _ in range(count)]}
        if surface.startswith("/api/v1"):
            body["time_range"] = {"from": timestamp(-120), "to": timestamp(120)}
        elif field != "session":
            body["session"] = [stack.tenants[0].ids["project_id"]]
        before = stack.snapshot()
        response = stack.request(stack.tenants[0], "POST", surface, body=body)
        assert before == stack.snapshot()
        if (
            finding
            and count == 1001
            and response.status_code == 200
            and response.json()["runs"] == []
        ):
            raise KnownLimitFailure("runs query accepted 1001 ids")
        assert response.status_code == expected, (
            surface,
            count,
            response.status_code,
            response.text[:200],
        )
        assert before == stack.snapshot()


def test_lim030_example_id_lists(stack: Stack) -> None:
    tenant = stack.tenants[0]
    for count, expected in ((1000, 200), (1001, 422)):
        query = [("id", uid()) for _ in range(count)]
        query.append(("dataset", tenant.ids["dataset_id"]))
        before = stack.snapshot()
        response = stack.request(tenant, "GET", "/langsmith/examples?" + urlencode(query))
        assert before == stack.snapshot()
        assert response.status_code == expected
    example_ids = [uid() for _ in range(1000)]
    stack.create(
        tenant,
        f"/api/v1/datasets/{tenant.ids['dataset_id']}/examples",
        {
            "examples": [{"id": identifier, "inputs": {}} for identifier in example_ids],
        },
    )
    query = [("example_ids", identifier) for identifier in [*example_ids, uid()]]
    before = stack.snapshot()
    response = stack.request(tenant, "DELETE", "/langsmith/examples?" + urlencode(query))
    assert before == stack.snapshot()
    assert response.status_code == 422
    query = [("example_ids", identifier) for identifier in example_ids]
    response = stack.request(tenant, "DELETE", "/langsmith/examples?" + urlencode(query))
    assert response.status_code == 200
    for identifier in example_ids[:1] + example_ids[-1:]:
        assert stack.request(tenant, "GET", "/langsmith/examples/" + identifier).status_code == 404


@pytest.mark.parametrize(
    ("field", "maximum"), [("experiment_ids", 10), ("feedback_keys", 100), ("limit", 200)]
)
def test_lim036_comparison_request_bounds(stack: Stack, field: str, maximum: int) -> None:
    for size, expected in ((maximum, 200), (maximum + 1, 400)):
        body: dict[str, Any] = {"experiment_ids": [stack.tenants[0].ids["experiment_id"]]}
        if field == "limit":
            body[field] = size
        elif field == "feedback_keys":
            body[field] = [f"key{i}" for i in range(size)]
        else:
            # Distinct live experiment projects prevent de-duplication concealing the boundary.
            body[field] = [
                stack.create(
                    stack.tenants[0],
                    "/langsmith/sessions",
                    {
                        "name": uid(),
                        "reference_dataset_id": stack.tenants[0].ids["dataset_id"],
                    },
                )["id"]
                for _ in range(size)
            ]
        before = stack.snapshot()
        response = stack.request(stack.tenants[0], "POST", "/api/v1/experiments/compare", body=body)
        assert response.status_code == expected, (
            field,
            size,
            response.status_code,
            response.text[:200],
        )
        assert before == stack.snapshot()
