"""LIM-042: boundary writes persist exactly; refused writes cannot add revisions."""

from __future__ import annotations

import copy
import uuid
from typing import Any

import pytest

from orrery_e2e import api

pytestmark = pytest.mark.e2e

_SOURCE = "def evaluate(run, example):\n    return {'score': 1}\n"


def _body(kind: str) -> dict[str, Any]:
    body: dict[str, Any] = {"name": f"limits-{uuid.uuid4().hex}", "kind": kind}
    if kind == "code":
        body.update(feedback_keys=["score"], config={"source": _SOURCE})
    else:
        body["config"] = {
            "model": "test-only-no-call",
            "messages": [{"role": "user", "content": "OK"}],
            "output_schema": {
                "type": "object",
                "properties": {"score": {"type": "string"}},
                "required": ["score"],
                "additionalProperties": False,
            },
        }
    return body


def _set_boundary(body: dict[str, Any], field: str, size: int | float) -> None:
    config = body["config"]
    if field in {"name", "description"}:
        body[field] = "x" * int(size)
    elif field == "feedback_keys":
        body[field] = [f"key{i}" for i in range(int(size))]
    elif field == "source":
        config[field] = _SOURCE + "#" * (int(size) - len(_SOURCE)) if size else ""
    elif field == "model":
        config[field] = "x" * int(size)
    elif field == "messages":
        config[field] = [{"role": "user", "content": "x"} for _ in range(int(size))]
    elif field == "template_bytes":
        config["messages"] = [{"role": "user", "content": "x" * int(size)}]
    elif field in {"properties", "property_name", "enum"}:
        names = [f"key{i}" for i in range(int(size))] if field == "properties" else ["score"]
        if field == "property_name":
            names = ["x" * int(size)]
        props = {name: {"type": "string"} for name in names}
        if field == "enum":
            props["score"]["enum"] = [f"v{i}" for i in range(int(size))]  # type: ignore[assignment]
        config["output_schema"].update(properties=props, required=names)
    else:
        config[field] = size


@pytest.mark.parametrize(
    ("kind", "field", "accepted", "refused"),
    [
        ("code", "name", 1, 0),
        ("code", "name", 256, 257),
        ("code", "description", 4096, 4097),
        ("code", "source", 65536, 65537),
        ("code", "source", len(_SOURCE), 0),
        ("code", "timeout_seconds", 1, 0),
        ("code", "timeout_seconds", 300, 301),
        ("code", "memory_mb", 64, 63),
        ("code", "memory_mb", 4096, 4097),
        ("code", "feedback_keys", 1, 0),
        ("code", "feedback_keys", 20, 21),
        ("llm_judge", "messages", 1, 0),
        ("llm_judge", "messages", 50, 51),
        ("llm_judge", "template_bytes", 65536, 65537),
        ("llm_judge", "model", 1, 0),
        ("llm_judge", "model", 256, 257),
        ("llm_judge", "temperature", 0, -0.0000001),
        ("llm_judge", "temperature", 2, 2.0000001),
        ("llm_judge", "max_tokens", 1, 0),
        ("llm_judge", "max_tokens", 16384, 16385),
        ("llm_judge", "properties", 1, 0),
        ("llm_judge", "properties", 20, 21),
        ("llm_judge", "property_name", 1, 0),
        ("llm_judge", "property_name", 64, 65),
        ("llm_judge", "enum", 1, 0),
        ("llm_judge", "enum", 50, 51),
    ],
)
def test_acceptance_evaluator_boundary_replacements_are_atomic(
    auth_orrery: tuple[str, str, str], kind: str, field: str, accepted: float, refused: float
) -> None:
    body = _body(kind)
    credential = None
    if kind == "llm_judge":
        credential = api.post(
            auth_orrery[0],
            "/provider-credentials",
            {
                "name": f"limits-{uuid.uuid4().hex}",
                "provider": "openai_compatible",
                "base_url": "https://openrouter.ai/api/v1",
                "api_key": "fake-acceptance-no-provider-call",
            },
            key=auth_orrery[1],
        )
        body["provider_credential_id"] = credential["id"]
    original = api.post(auth_orrery[0], "/evaluators", body, key=auth_orrery[1])
    path = f"/evaluators/{original['id']}"
    try:
        _set_boundary(body, field, accepted)
        valid = api.put(auth_orrery[0], path, body, key=auth_orrery[1])
        assert valid["revision"] == original["revision"] + 1
        assert valid["name"] == body["name"]
        assert valid["description"] == body.get("description")
        for name, value in body["config"].items():
            assert valid["config"][name] == value
        expected_keys = (
            body["feedback_keys"]
            if kind == "code"
            else list(body["config"]["output_schema"]["properties"])
        )
        assert valid["feedback_keys"] == expected_keys
        assert api.get(auth_orrery[0], path, key=auth_orrery[1]) == valid
        invalid = copy.deepcopy(body)
        _set_boundary(invalid, field, refused)
        with pytest.raises(api.ApiError) as error:
            api.put(auth_orrery[0], path, invalid, key=auth_orrery[1])
        assert error.value.status == 400
        assert error.value.body["error"]["code"] == "invalid_request"
        assert error.value.body["error"]["message"]
        assert api.get(auth_orrery[0], path, key=auth_orrery[1]) == valid
    finally:
        api.delete(auth_orrery[0], path, key=auth_orrery[1])
        if credential is not None:
            api.delete(
                auth_orrery[0], f"/provider-credentials/{credential['id']}", key=auth_orrery[1]
            )
