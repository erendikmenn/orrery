"""Adapter regressions; these are not substitutes for live product verification."""

import base64

import httpx
from orrery_oracle_live.domains.common import Context


def test_surface_headers_and_multipart_recording():
    context = Context("http://oracle.invalid", 1)
    context.workspace = "workspace"
    seen = []

    def answer(request):
        seen.append(request)
        return httpx.Response(200, json={})

    context.client.close()
    context.client = httpx.Client(
        base_url="http://oracle.invalid", transport=httpx.MockTransport(answer)
    )
    try:
        context.request("GET", "/api/v1/datasets")
        context.request(
            "POST",
            "/langsmith/v1/platform/datasets/id/examples",
            files=[("example", (None, "{}", "application/json"))],
        )
        assert seen[0].headers["X-Workspace-Id"] == "workspace"
        assert seen[1].headers["X-Tenant-Id"] == "workspace"
        assert base64.b64decode(context.log[1]["body_base64"]) == seen[1].content
    finally:
        context.close()


def test_key_response_is_redacted_before_recording(monkeypatch):
    context = Context("http://oracle.invalid", 1)
    context.client.close()
    context.client = httpx.Client(
        base_url="http://oracle.invalid",
        transport=httpx.MockTransport(
            lambda request: httpx.Response(201, json={"id": "synthetic", "key": "fake-local-only"})
        ),
    )
    try:
        answer = context.request("POST", "/api/v1/api-keys", {"name": "test"}, status=201)
        assert "key" not in answer
        assert "fake-local-only" not in str(context.log)
        assert answer["secret_role"] == "ORACLE_KEY_synthetic"
    finally:
        context.close()
