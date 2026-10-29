"""LIM-019/031/032 dataset and example write boundaries on real stores."""

from __future__ import annotations

import json
from typing import Any

import pytest

from security.stack import Stack, uid


def dataset(stack: Stack) -> str:
    return str(stack.create(stack.tenants[0], "/api/v1/datasets", {"name": uid()})["id"])


@pytest.mark.parametrize("source", ["examples", "from-runs"])
def test_lim031_native_example_cardinality(stack: Stack, source: str) -> None:
    tenant = stack.tenants[0]
    identifier = dataset(stack)
    path = f"/api/v1/datasets/{identifier}/examples" + (
        "/from-runs" if source == "from-runs" else ""
    )
    for count, expected in ((1000, 201), (1001, 400), (0, 400)):
        body: dict[str, Any] = (
            {"runs": [{"run_id": tenant.ids["run_id"]}] * count}
            if source == "from-runs"
            else {"examples": [{"inputs": {}} for _ in range(count)]}
        )
        before = stack.snapshot() if expected == 400 else None
        response = stack.http.post(
            stack.endpoint + path,
            json=body,
            headers={"x-api-key": tenant.keys["valid"]},
            timeout=600,
        )
        if before is not None:
            assert before == stack.snapshot()
        assert response.status_code == expected, (
            source,
            count,
            response.status_code,
            response.text[:200],
        )


@pytest.mark.parametrize(("shape", "maximum"), [("splits", 64), ("split-name", 256)])
def test_lim032_split_count_and_name_bytes(stack: Stack, shape: str, maximum: int) -> None:
    identifier = dataset(stack)
    path = f"/api/v1/datasets/{identifier}/examples"
    for size, expected in ((maximum, 201), (maximum + 1, 400), (0, 400)):
        splits = [f"split{i}" for i in range(size)] if shape == "splits" else ["a" * size]
        before = stack.snapshot() if expected == 400 else None
        response = stack.request(
            stack.tenants[0], "POST", path, body={"examples": [{"inputs": {}, "splits": splits}]}
        )
        if before is not None:
            assert before == stack.snapshot()
        assert response.status_code == expected, (
            shape,
            size,
            response.status_code,
            response.text[:200],
        )


def test_lim032_dataset_utf8_name_bytes_and_tags(stack: Stack) -> None:
    tenant = stack.tenants[0]
    before: dict[str, str] | None
    created = stack.create(tenant, "/api/v1/datasets", {"name": "ü" * 512})
    for name in ("ü" * 512 + "a", "bad\x00name"):
        before = stack.snapshot()
        response = stack.request(tenant, "POST", "/api/v1/datasets", body={"name": name})
        assert before == stack.snapshot()
        assert response.status_code == 400
    identifier = created["id"]
    stack.create(tenant, f"/api/v1/datasets/{identifier}/examples", {"examples": [{"inputs": {}}]})
    for tag, expected in (("a" * 256, 200), ("a" * 257, 400), ("latest", 400)):
        before = stack.snapshot() if expected == 400 else None
        response = stack.request(
            tenant, "PUT", f"/api/v1/datasets/{identifier}/tags/{tag}", body={"version": 1}
        )
        if before is not None:
            assert before == stack.snapshot()
        assert response.status_code == expected, (len(tag), response.status_code)


@pytest.mark.parametrize(
    ("field", "maximum"),
    [("content-type", 255), ("name", 1024), ("per-example", 100), ("per-request", 1000)],
)
def test_lim019_031_032_example_attachment_limits_are_atomic(
    stack: Stack, field: str, maximum: int
) -> None:
    tenant = stack.tenants[0]
    identifier = dataset(stack)
    path = f"/langsmith/v1/platform/datasets/{identifier}/examples"
    for size in (maximum, maximum + 1):
        parts: list[tuple[str, bytes, str]] = []
        examples = 11 if field == "per-request" else 1
        for index in range(examples):
            example = uid()
            parts.extend(
                [
                    (example, b"{}", "application/json"),
                    (example + ".inputs", b"{}", "application/json"),
                ]
            )
            count = (
                (size // examples + (index < size % examples))
                if field == "per-request"
                else size
                if field == "per-example"
                else 1
            )
            for attachment in range(count):
                name = "a" * size if field == "name" else f"attachment{attachment}"
                media = (
                    "application/" + "a" * (size - 12) if field == "content-type" else "text/plain"
                )
                parts.append((example + ".attachment." + name, b"fixture", media))
        expected = 200 if size == maximum else 413 if field == "per-request" else 422
        before = stack.snapshot() if size > maximum else None
        response = stack.multipart(tenant, path, parts)
        if before is not None:
            assert before == stack.snapshot()
        assert response.status_code == expected, (
            field,
            size,
            response.status_code,
            response.text[:200],
        )


@pytest.mark.parametrize("surface", ["bulk", "multipart", "legacy-bytes"])
def test_lim031_full_legacy_and_multipart_example_limits(
    stack: Stack, request: pytest.FixtureRequest, surface: str
) -> None:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("20,000-example and 64 MiB probes: just security limits")
    tenant = stack.tenants[0]
    identifier = dataset(stack)
    for extra in (0, 1):
        before = stack.snapshot() if extra else None
        if surface == "bulk":
            response = stack.request(
                tenant,
                "POST",
                "/langsmith/examples/bulk",
                body=[{"dataset_id": identifier, "inputs": {}} for _ in range(20000 + extra)],
            )
        elif surface == "legacy-bytes":
            body = json.dumps({"dataset_id": identifier, "inputs": {}}).encode()
            body += b" " * ((64 << 20) + extra - len(body))
            response = stack.http.post(
                stack.endpoint + "/langsmith/examples",
                content=body,
                headers={"content-type": "application/json", "x-api-key": tenant.keys["valid"]},
                timeout=180,
            )
        else:
            parts = []
            for _ in range(20000 + extra):
                example = uid()
                parts.extend(
                    [
                        (example, b"{}", "application/json"),
                        (example + ".inputs", b"{}", "application/json"),
                    ]
                )
            response = stack.multipart(
                tenant, f"/langsmith/v1/platform/datasets/{identifier}/examples", parts
            )
        if before is not None:
            assert before == stack.snapshot()
        assert response.status_code == (413 if extra else 200), (
            surface,
            response.status_code,
            response.text[:200],
        )
