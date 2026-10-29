"""LIM-007 real HTTP/gRPC admission under a fully reserved ingest budget."""

import socket
import time
from collections.abc import Iterator

import grpc  # type: ignore[import-untyped]
import pytest

from security.stack import Stack


@pytest.fixture(scope="module", params=["default", "lowered"])
def pressure_stack(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-heavy"):
        pytest.skip("bounded admission pressure: just security limits")
    default = request.param == "default"
    service = Stack(
        port_offset=40,
        settings={
            "ORRERY_INGEST_MAX_BODY_BYTES": str(64 << 20 if default else 1 << 20),
            "ORRERY_INGEST_MAX_DECODED_BYTES": str(256 << 20 if default else 2 << 20),
            "ORRERY_INGEST_BUFFER_BYTES": str(1 << 30 if default else 16 << 20),
            "ORRERY_INGEST_BUFFER_WAIT_MS": "5000" if default else "20",
        },
    )
    try:
        service.start()
        yield service
    finally:
        service.close()


def test_lim007_full_budget_waits_then_refuses_without_writes(pressure_stack: Stack) -> None:
    stack = pressure_stack
    tenant = stack.tenants[0]
    size = int(stack.env["ORRERY_INGEST_MAX_BODY_BYTES"])
    budget = int(stack.env["ORRERY_INGEST_BUFFER_BYTES"])
    wait = int(stack.env["ORRERY_INGEST_BUFFER_WAIT_MS"]) / 1000
    holders = []
    before = stack.snapshot()
    try:
        for _ in range(budget // size):
            connection = socket.create_connection(
                ("127.0.0.1", int(stack.env["ORRERY_E2E_AUTH_PORT"])), timeout=10
            )
            holders.append(connection)
            # Send the credential only inline; no raw secret-bearing header is retained in locals.
            connection.sendall(
                (
                    "POST /langsmith/runs HTTP/1.1\r\nHost: localhost\r\n"
                    "Content-Type: application/json\r\nExpect: 100-continue\r\n"
                    "Connection: close\r\n"
                    + f"Content-Length: {size}\r\nx-api-key: {tenant.keys['valid']}\r\n\r\n"
                ).encode()
            )
            reply = connection.recv(1024)
            assert reply.startswith(b"HTTP/1.1 100 Continue"), reply
            connection.sendall(b"{")
        # Each 100 Continue proves its whole declared body reservation was acquired.
        for path in ("/langsmith/runs", "/v1/traces"):
            start = time.monotonic()
            response = stack.request(
                tenant, "POST", path, content=b"{}", headers={"content-type": "application/json"}
            )
            assert response.status_code == 429
            assert int(response.headers["retry-after"]) >= 1
            assert time.monotonic() - start >= wait
            assert before == stack.snapshot()
        with grpc.insecure_channel(
            "127.0.0.1:" + stack.env["ORRERY_E2E_AUTH_GRPC_PORT"]
        ) as channel:
            export = channel.unary_unary(
                "/opentelemetry.proto.collector.trace.v1.TraceService/Export"
            )
            with pytest.raises(grpc.RpcError) as error:
                export(b"\x7a\x01x", metadata=[("x-api-key", tenant.keys["valid"])], timeout=10)
            assert error.value.code() == grpc.StatusCode.UNAVAILABLE
            assert any(
                key == "grpc-status-details-bin" and b"google.rpc.RetryInfo" in value
                for key, value in error.value.trailing_metadata()
            )
        assert before == stack.snapshot()
    finally:
        for connection in holders:
            connection.close()
    deadline = time.monotonic() + 5
    while True:
        response = stack.request(tenant, "POST", "/v1/traces", body={"resourceSpans": []})
        if response.status_code == 200:
            break
        assert response.status_code == 429
        assert time.monotonic() < deadline
    assert stack.http.get(stack.endpoint + "/healthz").status_code == 200


def test_lim025_query_payload_page_64_mib_and_one_over(pressure_stack: Stack) -> None:
    import gzip
    import json

    from security.test_limits import run_body

    stack = pressure_stack
    if int(stack.env["ORRERY_INGEST_MAX_BODY_BYTES"]) < 64 << 20:
        pytest.skip("fixed page limit exercised once with the default ingest settings")
    tenant = stack.tenants[0]
    identifiers = []
    for _ in range(2):
        body = run_body()
        body.pop("inputs")
        body["outputs"] = {"v": "a" * ((32 << 20) - 8)}
        identifiers.append(body["id"])
        assert stack.request(tenant, "POST", "/langsmith/runs", body=body).status_code == 202
    before = stack.snapshot()
    response = stack.request(tenant, "POST", "/langsmith/runs/query", body={"id": identifiers})
    assert response.status_code == 200
    assert len(response.json()["runs"]) == 2
    assert before == stack.snapshot()
    del response
    update = {"outputs": {"v": "a" * ((32 << 20) - 7)}}
    assert (
        stack.request(tenant, "PATCH", "/langsmith/runs/" + identifiers[1], body=update).status_code
        == 202
    )
    before = stack.snapshot()
    response = stack.request(tenant, "POST", "/langsmith/runs/query", body={"id": identifiers})
    assert response.status_code == 200
    assert len(response.json()["runs"]) == 1
    assert before == stack.snapshot()
    del response
    # A single payload larger than the page budget must still be retrievable.
    body = run_body()
    body.pop("inputs")
    body["outputs"] = {"v": "a" * ((64 << 20) - 7)}
    wire = gzip.compress(json.dumps(body, separators=(",", ":")).encode())
    assert (
        stack.request(
            tenant,
            "POST",
            "/langsmith/runs",
            content=wire,
            headers={"content-type": "application/json", "content-encoding": "gzip"},
        ).status_code
        == 202
    )
    before = stack.snapshot()
    response = stack.request(tenant, "POST", "/langsmith/runs/query", body={"id": [body["id"]]})
    assert response.status_code == 200
    assert len(response.json()["runs"]) == 1
    assert len(response.json()["runs"][0]["outputs"]["v"]) == (64 << 20) - 7
    assert before == stack.snapshot()
