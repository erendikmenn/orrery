"""LIM-009 multipart framing bytes must remain bounded on both write surfaces."""

import pytest

from security.stack import Stack, uid


@pytest.mark.parametrize("surface", ["runs", "examples"])
def test_lim009_exact_envelope_and_one_byte_over(stack: Stack, surface: str) -> None:
    tenant = stack.tenants[0]
    for size in (65536, 65537):
        identifier = uid()
        if surface == "runs":
            part = "unknown"
            payload = b"{}"
            path = "/langsmith/runs/multipart"
            suffix = b"\r\n--limit--\r\n"
            expected = 202
        else:
            part = identifier
            payload = b"{}"
            path = f"/langsmith/v1/platform/datasets/{tenant.ids['dataset_id']}/examples"
            suffix = (
                f'\r\n--limit\r\nContent-Disposition: form-data; name="{identifier}.inputs"\r\n'
                "Content-Type: application/json\r\n\r\n{}\r\n--limit--\r\n"
            ).encode()
            expected = 200
        prefix = (
            f'--limit\r\nContent-Disposition: form-data; name="{part}"\r\n'
            "Content-Type: application/json\r\nX-Padding: "
        ).encode()
        end = b"\r\n\r\n"
        # The first boundary and part headers, before the parser hands out part data.
        overhead = len(prefix + end)
        body = prefix + b"a" * (size - overhead) + end + payload + suffix
        before = stack.snapshot() if size > 65536 else None
        response = stack.request(
            tenant,
            "POST",
            path,
            content=body,
            headers={"content-type": "multipart/form-data; boundary=limit"},
        )
        if size > 65536:
            assert response.status_code == 422
            assert before == stack.snapshot()
        else:
            assert response.status_code == expected
