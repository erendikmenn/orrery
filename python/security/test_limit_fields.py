"""Independent AC LIM boundary values at the public JSON API.

Successful writes are read back; rejected writes compare every store. Values
come from the campaign criteria, not from the validators being exercised.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

import pytest

from security.stack import Stack, uid


@dataclass(frozen=True)
class Boundary:
    criterion: str
    surface: str
    field: str
    low: int
    high: int
    shape: str = "number"

    @property
    def label(self) -> str:
        return f"{self.criterion}:{self.surface}:{self.field}:{self.shape}"


BOUNDS = [
    Boundary("LIM-032", "datasets", "name", 1, 1024, "string"),
    Boundary("LIM-037", "model-prices", "provider", 1, 128, "string"),
    Boundary("LIM-037", "model-prices", "model_pattern", 1, 512, "string"),
    Boundary("LIM-037", "model-prices", "input_usd_per_million", 0, 1000000),
    Boundary("LIM-037", "model-prices", "output_usd_per_million", 0, 1000000),
    Boundary("LIM-037", "model-prices", "priority", -1000000, 1000000),
    Boundary("LIM-037", "model-prices", "input_price_details", 0, 32, "map"),
    Boundary("LIM-037", "model-prices", "output_price_details", 0, 32, "map"),
    Boundary("LIM-037", "model-prices", "input_price_details", 1, 64, "map-key"),
    Boundary("LIM-037", "model-prices", "output_price_details", 1, 64, "map-key"),
    Boundary("LIM-038", "provider-credentials", "base_url", 30, 2048, "url"),
    Boundary("LIM-038", "provider-credentials", "default_model", 1, 256, "string"),
    Boundary("LIM-038", "provider-credentials", "requests_per_minute", 1, 1000000),
    Boundary("LIM-038", "provider-credentials", "tokens_per_minute", 1, 1000000000),
    Boundary("LIM-038", "provider-credentials", "extra_headers", 0, 32, "headers"),
    Boundary("LIM-038", "provider-credentials", "extra_headers", 1, 128, "header-name"),
    Boundary("LIM-038", "provider-credentials", "extra_headers", 0, 4096, "header-value"),
    Boundary("LIM-042", "evaluators-code", "name", 1, 256, "string"),
    Boundary("LIM-042", "evaluators-code", "description", 0, 4096, "string"),
    Boundary("LIM-042", "evaluators-code", "feedback_keys", 1, 20, "strings"),
    Boundary("LIM-042", "evaluators-code", "config.source", 1, 65536, "source"),
    Boundary("LIM-042", "evaluators-code", "config.timeout_seconds", 1, 300),
    Boundary("LIM-042", "evaluators-code", "config.memory_mb", 64, 4096),
    Boundary("LIM-042", "evaluators-judge", "config.model", 1, 256, "string"),
    Boundary("LIM-042", "evaluators-judge", "config.temperature", 0, 2),
    Boundary("LIM-042", "evaluators-judge", "config.max_tokens", 1, 16384),
    Boundary("LIM-042", "evaluators-judge", "config.messages", 1, 50, "messages"),
    Boundary("LIM-042", "evaluators-judge", "config.messages", 0, 65536, "template"),
    Boundary("LIM-042", "evaluators-judge", "config.output_schema.properties", 1, 20, "properties"),
    Boundary(
        "LIM-042", "evaluators-judge", "config.output_schema.properties", 1, 64, "property-name"
    ),
    Boundary("LIM-042", "evaluators-judge", "config.output_schema.properties", 1, 50, "enum"),
    Boundary("LIM-043", "evaluator-rules", "name", 1, 256, "string"),
    Boundary("LIM-043", "evaluator-rules", "grace_seconds", 0, 3600),
    Boundary("LIM-043", "evaluator-rules", "sampling_rate", 0, 1, "sampling"),
    Boundary("LIM-044", "experiments", "repetitions", 1, 10),
    Boundary("LIM-044", "experiments", "target.temperature", 0, 2),
    Boundary("LIM-044", "experiments", "target.max_tokens", 1, 16384),
]


def body_for(stack: Stack, surface: str) -> dict[str, Any]:
    ids = stack.tenants[0].ids
    if surface == "model-prices":
        return {"model_pattern": uid(), "input_usd_per_million": 1, "output_usd_per_million": 1}
    if surface == "provider-credentials":
        return {
            "name": uid(),
            "base_url": "https://provider.invalid/v1",
            "api_key": "fake-limit-key",
        }
    if surface.startswith("evaluators-"):
        if surface.endswith("code"):
            return {
                "name": uid(),
                "kind": "code",
                "feedback_keys": ["score"],
                "config": {"source": "def evaluate(run, example): return {}"},
            }
        return {
            "name": uid(),
            "kind": "llm_judge",
            "provider_credential_id": ids["credential_id"],
            "config": {
                "model": "fake",
                "messages": [{"role": "user", "content": "judge"}],
                "output_schema": {"type": "object", "properties": {"score": {"type": "boolean"}}},
            },
        }
    if surface == "evaluator-rules":
        return {
            "name": uid(),
            "evaluator_id": ids["evaluator_id"],
            "target_kind": "project",
            "project_id": ids["project_id"],
            "enabled": False,
        }
    if surface == "experiments":
        return {
            "name": uid(),
            "dataset_id": ids["dataset_id"],
            "target": {
                "kind": "chat_completion",
                "provider_credential_id": ids["credential_id"],
                "model": "fake",
                "messages": [{"role": "user", "content": "test"}],
            },
        }
    return {"name": uid()}


def value_for(boundary: Boundary, size: int) -> Any:
    if boundary.shape == "number":
        return size
    if boundary.shape == "sampling":
        return {0: 0.0000001, 1: 1.0, 2: 1.0000001, -1: 0.0}[size]
    if boundary.shape == "string":
        return (uid().replace("-", "") + "a" * size)[:size]
    if boundary.shape == "source":
        prefix = "def evaluate(run, example): return {}\n#"
        return (prefix + "a" * size)[:size]
    if boundary.shape == "url":
        return "https://provider.invalid/" + "a" * (size - len("https://provider.invalid/"))
    if boundary.shape in ("map", "headers"):
        return {f"x-{index}": 1 if boundary.shape == "map" else "v" for index in range(size)}
    if boundary.shape == "map-key":
        return {"a" * size: 1}
    if boundary.shape == "header-name":
        return {"a" * size: "v"}
    if boundary.shape == "header-value":
        return {"x-limit": "a" * size}
    if boundary.shape == "strings":
        return [f"key_{index}" for index in range(size)]
    if boundary.shape == "messages":
        return [{"role": "user", "content": "x"} for _ in range(size)]
    if boundary.shape == "template":
        return [{"role": "user", "content": "a" * size}]
    if boundary.shape == "properties":
        return {f"key_{index}": {"type": "boolean"} for index in range(size)}
    if boundary.shape == "property-name":
        return {"a" * size: {"type": "boolean"}}
    if boundary.shape == "enum":
        return {"score": {"type": "string", "enum": [f"v{index}" for index in range(size)]}}
    raise AssertionError(boundary.shape)


CASES = [
    (bound, position)
    for bound in BOUNDS
    for position in ("low", "high", "over", "under")
    if not (
        position == "under"
        and ((bound.low == 0 and bound.shape not in ("number", "sampling")) or bound.shape == "url")
    )
]


@pytest.mark.parametrize(("boundary", "position"), CASES, ids=[f"{b.label}:{p}" for b, p in CASES])
def test_public_field_boundaries_have_exact_status_and_rejections_are_atomic(
    stack: Stack,
    boundary: Boundary,
    position: str,
) -> None:
    size = {
        "low": boundary.low,
        "high": boundary.high,
        "over": boundary.high + 1,
        "under": boundary.low - 1,
    }[position]
    body = body_for(stack, boundary.surface)
    target = body
    *parents, field = boundary.field.split(".")
    for parent in parents:
        target = target[parent]
    target[field] = value_for(boundary, size)
    surface = "evaluators" if boundary.surface.startswith("evaluators-") else boundary.surface
    path = "/api/v1/" + surface
    refused = position in ("under", "over") or (boundary.shape == "source" and size <= 1)
    before = stack.snapshot() if refused else None
    response = stack.request(stack.tenants[0], "POST", path, body=body)
    if refused:
        assert before == stack.snapshot(), boundary.label
        assert response.status_code == 400, (
            boundary.label,
            response.status_code,
            response.text[:300],
        )
    else:
        assert response.status_code == (202 if surface == "experiments" else 201), (
            boundary.label,
            response.status_code,
            response.text[:300],
        )
        identifier = response.json()["id"]
        # Model-price rows are append-only and have a list rather than detail route.
        if surface == "model-prices":
            read = stack.request(stack.tenants[0], "GET", path + "?limit=200")
            assert identifier in [row["id"] for row in read.json()["items"]]
        else:
            read = stack.request(stack.tenants[0], "GET", path + "/" + identifier)
            assert read.status_code == 200
        if surface == "experiments":
            # Prevent its scheduler from producing unrelated mutations in later snapshots.
            stack.request(stack.tenants[0], "POST", path + "/" + identifier + "/cancel")


def test_lim045_request_id_boundaries(stack: Stack) -> None:
    for supplied, preserved in (("a" * 128, True), ("a" * 129, False), ("", False), ("a b", False)):
        before = stack.snapshot()
        response = stack.request(
            stack.tenants[0], "GET", "/api/v1/projects", headers={"x-request-id": supplied}
        )
        assert response.status_code == 200
        assert (response.headers["x-request-id"] == supplied) is preserved
        assert len(response.headers["x-request-id"]) <= 128
        assert before == stack.snapshot()
