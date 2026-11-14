"""A code evaluator run by the supervised worker reaches no TCP listener of
orrery or its stores and no outside or instance metadata address, and, where
the host allows its empty network namespace, sends no UDP datagram (ADR 0043,
docs/architecture.md section 10)."""

from __future__ import annotations

import errno
import os
import socket
import time
import uuid
from typing import Any
from urllib.parse import urlsplit

import langsmith
import pytest
from langsmith import traceable, tracing_context

from orrery_e2e import api
from orrery_worker.evaluators.sandbox import empty_network_gap, network_gap

# The supervised worker runs on this host: where the kernel cannot isolate the
# network, there is no isolation to test, and this case skips.
pytestmark = [
    pytest.mark.e2e,
    pytest.mark.skipif(
        network_gap() is not None, reason="this kernel cannot isolate the network (ADR 0043)"
    ),
]

# Each target is tried with connect() only: a refused connect sends no SYN,
# so nothing reaches the outside or metadata addresses. One datagram goes to
# the test's UDP port on this host.
SOURCE = """
import socket

def evaluate(run, example):
    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        u.sendto(b"udp", ("127.0.0.1", UDP_PORT))
        udp = 0
    except OSError as error:
        udp = error.errno or -1
    found = {}
    for name, (host, port) in TARGETS.items():
        family = socket.AF_INET6 if ":" in host else socket.AF_INET
        s = socket.socket(family, socket.SOCK_STREAM)
        s.settimeout(3)
        try:
            s.connect((host, port))
            found[name] = 0
        except OSError as error:
            found[name] = error.errno or -1
        finally:
            s.close()
    return {"score": 1, "value": {"tcp": found, "udp": udp}}
"""


def _address(url: str) -> tuple[str, int]:
    parts = urlsplit(url if "://" in url else f"tcp://{url}")
    assert parts.hostname is not None
    assert parts.port is not None
    return parts.hostname, parts.port


def _targets(orrery_endpoint: str, auth_endpoint: str) -> dict[str, tuple[str, int]]:
    targets = {
        "orrery": _address(orrery_endpoint),
        "orrery-auth": _address(auth_endpoint),
        "outside": ("192.0.2.1", 443),
        "instance-metadata": ("169.254.169.254", 80),
    }
    # The stores' ports only (their URLs hold credentials: never shown).
    for name, setting in [
        ("otlp-grpc", "ORRERY_E2E_OTLP_GRPC_ENDPOINT"),
        ("postgres", "ORRERY_DATABASE_URL"),
        ("clickhouse", "ORRERY_CLICKHOUSE_URL"),
    ]:
        value = os.environ.get(setting)
        if value:
            host, port = _address(value)
            targets[name] = ("127.0.0.1" if host == "localhost" else host, port)
    return targets


def _target_run(endpoint: str, key: str) -> uuid.UUID:
    client = langsmith.Client(api_url=f"{endpoint}/langsmith", api_key=key)
    project = f"sandbox-network-{uuid.uuid4().hex[:8]}"
    run_id = uuid.uuid4()

    @traceable(name="answer")
    def answer(question: str) -> dict[str, str]:
        return {"answer": question}

    with tracing_context(enabled=True, client=client, project_name=project):
        answer("q", langsmith_extra={"run_id": run_id})
    client.flush()
    client.close()
    return run_id


def _wait_for_run(endpoint: str, key: str, run_id: str) -> Any:
    deadline = time.monotonic() + 60
    while True:
        try:
            return api.get(endpoint, f"/runs/{run_id}", key=key)
        except api.ApiError as error:
            if error.status != 404:
                raise
        assert time.monotonic() < deadline, "the evaluator run never appeared"
        time.sleep(0.5)


def test_a_code_evaluator_reaches_no_tcp_listener_of_orrery_and_no_outside_address(
    orrery_endpoint: str, auth_orrery: tuple[str, str, str]
) -> None:
    endpoint, key, _ = auth_orrery
    targets = _targets(orrery_endpoint, endpoint)
    target = _target_run(endpoint, key)
    datagrams = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    datagrams.bind(("127.0.0.1", 0))
    datagrams.settimeout(1)
    source = f"TARGETS = {targets!r}\nUDP_PORT = {datagrams.getsockname()[1]}\n{SOURCE}"
    tested = None
    deadline = time.monotonic() + 60
    while tested is None or tested["status"] in {"queued", "running"}:
        # The target run may not be readable yet: the dry run is retried.
        try:
            tested = api.post(
                endpoint,
                "/evaluators/test",
                {
                    "evaluator": {
                        "name": "sandbox-network",
                        "kind": "code",
                        "feedback_keys": ["reach"],
                        "config": {"source": source, "timeout_seconds": 30},
                    },
                    "run_id": str(target),
                    "wait_seconds": 60,
                },
                key=key,
            )
        except api.ApiError as error:
            if error.status != 404:
                raise
        assert time.monotonic() < deadline, "the dry run never ran"
        if tested is None:
            time.sleep(0.5)
    assert tested["status"] == "succeeded", tested["last_error"]
    [preview] = tested["result"]["feedback"]
    assert preview["is_error"] is False, preview["comment"]
    reached = preview["value"]["tcp"]
    assert set(reached) == set(targets)
    refused = {name: errno.errorcode.get(found, found) for name, found in reached.items()}
    assert refused == dict.fromkeys(targets, "EACCES")
    try:
        arrived = datagrams.recv(16)
    except TimeoutError:
        arrived = None
    finally:
        datagrams.close()
    if empty_network_gap() is None:
        assert preview["value"]["udp"] == errno.ENETUNREACH
        assert arrived is None
    else:
        assert preview["value"]["udp"] == 0
        assert arrived == b"udp"
    run = _wait_for_run(endpoint, key, tested["result"]["evaluator_run_id"])
    assert run["metadata"]["orrery_code_sandbox"] == "network-isolated"
