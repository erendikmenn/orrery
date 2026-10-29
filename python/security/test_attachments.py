"""SEC-013 and signed attachment authority (compatibility contract §7.3)."""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
import time
from typing import Any
from urllib.parse import urlsplit

import pytest

from orrery_e2e.secrets import SecretText
from security.stack import Stack


def b64(value: bytes) -> str:
    return base64.urlsafe_b64encode(value).decode().rstrip("=")


def signed(stack: Stack, claims: dict[str, Any]) -> SecretText:
    payload = json.dumps(claims, separators=(",", ":")).encode()
    return SecretText(
        b64(payload)
        + "."
        + b64(
            hmac.digest(
                base64.b64decode(stack.env["ORRERY_URL_SIGNING_KEY"]), payload, hashlib.sha256
            )
        )
    )


def attachment(stack: Stack) -> tuple[str, dict[str, Any]]:
    tenant = stack.tenants[0]
    response = stack.request(tenant, "GET", f"/langsmith/runs/{tenant.ids['run_id']}")
    assert response.status_code == 200
    url = SecretText(response.json()["s3_urls"]["attachment.sample"]["presigned_url"])
    token = urlsplit(url).path.rsplit("/", 1)[1]
    payload = token.split(".")[0]
    return url, json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))


def test_attachment_download_is_a_sandboxed_private_download(stack: Stack) -> None:
    url, _ = attachment(stack)
    response = stack.http.get(url)
    assert response.status_code == 200
    assert response.content == b"<script>fixture</script>"
    assert response.headers["content-disposition"] == "attachment"
    assert response.headers["x-content-type-options"] == "nosniff"
    assert response.headers["content-security-policy"] == "sandbox; default-src 'none'"
    assert response.headers["cache-control"].startswith("private,")


@pytest.mark.parametrize(
    "change",
    [
        "tamper",
        "wrong_signature",
        "expired",
        "expiry_boundary",
        "workspace",
        "traversal",
        "double_slash",
        "encoded_dot",
        "payload_key",
        "archive_key",
        "overlong",
        "extra_dot",
    ],
)
def test_invalid_signed_urls_are_refused_without_store_effects(stack: Stack, change: str) -> None:
    url, claims = attachment(stack)
    claims["e"] = int(time.time()) + 600
    token = SecretText(urlsplit(url).path.rsplit("/", 1)[1])
    if change == "tamper":
        token = SecretText(("A" if token[0] != "A" else "B") + token[1:])
    elif change == "wrong_signature":
        token = SecretText(token.split(".")[0] + "." + b64(bytes(32)))
    elif change in ("expired", "expiry_boundary"):
        claims["e"] = int(time.time()) - (60 if change == "expired" else 0)
        token = signed(stack, claims)
    elif change == "workspace":
        claims["w"] = stack.tenants[2].ids["workspace_id"]
        token = signed(stack, claims)
    elif change in ("traversal", "double_slash", "encoded_dot"):
        prefix, rest = claims["k"].split("/", 1)
        middle = {"traversal": "/../", "double_slash": "//", "encoded_dot": "/%2e%2e/"}[change]
        claims["k"] = prefix + middle + rest
        token = signed(stack, claims)
    elif change in ("payload_key", "archive_key"):
        claims["k"] = claims["w"] + ("/payloads/" if change == "payload_key" else "/archive/") + "x"
        token = signed(stack, claims)
    elif change == "overlong":
        token = SecretText("a" * 4097)
    else:
        token = SecretText(token + ".x")
    before = stack.snapshot()
    response = stack.request(stack.tenants[0], "GET", "/langsmith/attachments/" + token, key="none")
    assert response.status_code == 403
    assert response.json() == {"detail": "invalid or expired attachment URL"}
    assert before == stack.snapshot()


@pytest.mark.xfail(
    strict=True,
    reason="D3 / SEC-013: untrusted Host controls attachment origin; expires 2026-11-28",
)
def test_attachment_origin_does_not_follow_client_supplied_host(stack: Stack) -> None:
    tenant = stack.tenants[0]
    response = stack.request(
        tenant,
        "GET",
        f"/langsmith/runs/{tenant.ids['run_id']}",
        headers={"Host": "attacker.invalid"},
    )
    if response.status_code in (400, 403, 421):
        return
    assert response.status_code == 200
    url = response.json()["s3_urls"]["attachment.sample"]["presigned_url"]
    assert urlsplit(url).hostname != "attacker.invalid"
