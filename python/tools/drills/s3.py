"""Signed (SigV4) requests to the lane's S3-compatible store, path-style.

The credentials are the fake local-dev values of `deploy/.env.example`.
"""

from __future__ import annotations

import hashlib
import hmac
import http.client
import urllib.parse
from datetime import UTC, datetime


class S3Error(RuntimeError):
    """A refused or failed object store request (status only)."""


def s3_request(
    port: int,
    path: str,
    params: dict[str, str] | None,
    *,
    access_key: str,
    secret_key: str,
    method: str = "GET",
    content: bytes = b"",
) -> bytes:
    query = urllib.parse.urlencode(sorted((params or {}).items()), quote_via=urllib.parse.quote)
    date = datetime.now(UTC)
    stamp, day = date.strftime("%Y%m%dT%H%M%SZ"), date.strftime("%Y%m%d")
    digest = hashlib.sha256(content).hexdigest()
    host = f"127.0.0.1:{port}"
    canonical = (
        f"{method}\n{urllib.parse.quote(path)}\n{query}\nhost:{host}\n"
        f"x-amz-content-sha256:{digest}\nx-amz-date:{stamp}\n\n"
        f"host;x-amz-content-sha256;x-amz-date\n{digest}"
    )
    scope = f"{day}/us-east-1/s3/aws4_request"
    signing = ("AWS4" + secret_key).encode()
    for component in (day, "us-east-1", "s3", "aws4_request"):
        signing = hmac.new(signing, component.encode(), hashlib.sha256).digest()
    to_sign = (
        f"AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{hashlib.sha256(canonical.encode()).hexdigest()}"
    )
    signature = hmac.new(signing, to_sign.encode(), hashlib.sha256).hexdigest()
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        connection.request(
            method,
            urllib.parse.quote(path) + ("?" + query if query else ""),
            body=content or None,
            headers={
                "x-amz-date": stamp,
                "x-amz-content-sha256": digest,
                "Authorization": (
                    f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, "
                    f"SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}"
                ),
            },
        )
        response = connection.getresponse()
        body = response.read()
    finally:
        connection.close()
    if response.status not in (200, 204):
        raise S3Error(f"object store answered {response.status}")
    return body
