"""X13: a synthetic provider credential must not appear in observable sinks."""

import re

import zstandard

from security.stack import Stack

CANARY = "fake-security-canary-not-a-real-key"


def test_provider_canary_is_encrypted_and_absent_from_logs_metrics_rows_and_archive(
    stack: Stack,
) -> None:
    tenant = stack.tenants[0]
    for route in (
        "/api/v1/provider-credentials",
        f"/api/v1/provider-credentials/{tenant.ids['credential_id']}",
        "/metrics",
    ):
        response = stack.request(tenant, "GET", route)
        assert response.status_code == 200
        assert CANARY.encode() not in response.content
    for table in stack.pg_tables:
        assert re.fullmatch(r"[a-z_]+", table)
        assert (
            stack.sql(
                f"SELECT EXISTS(SELECT 1 FROM {table} t "
                f"WHERE strpos(to_jsonb(t)::text,'{CANARY}') > 0)"
            )
            == "f"
        )
    for table in stack.ch_tables:
        assert re.fullmatch(r"[a-z0-9_]+", table)
        for row in stack.ch(f"SELECT * FROM {table} FORMAT JSONEachRow"):
            assert CANARY not in str(row)
    for path in stack.directory.glob("*.jsonl"):
        assert CANARY.encode() not in path.read_bytes()
    for path in stack.blobs.rglob("*"):
        if not path.is_file():
            continue
        with path.open("rb") as stream:
            prefix = stream.read(4)
            stream.seek(0)
            if prefix == b"\x28\xb5\x2f\xfd":
                with zstandard.ZstdDecompressor().stream_reader(stream) as decoded:
                    content = decoded.read(16 * 1024 * 1024)
                    assert not decoded.read(1), "canary scan size bound exceeded"
            else:
                content = stream.read()
        assert CANARY.encode() not in content
