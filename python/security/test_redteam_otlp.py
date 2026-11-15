"""Red-team OTLP storage checks follow the submitted span's mapped run identity."""

from __future__ import annotations

import gzip
import json
import time
from itertools import cycle
from types import SimpleNamespace
from typing import Any, cast
from uuid import UUID

import pytest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

from orrery_e2e.secrets import SecretText
from security import wire
from security.redteam import surfaces
from security.redteam.core import Answer, Round
from security.stack import Tenant


@pytest.fixture(autouse=True)
def fixed_ids(monkeypatch: pytest.MonkeyPatch) -> None:
    ids = cycle(("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"))
    monkeypatch.setattr(surfaces, "uid", lambda: next(ids))


class OtlpRound:
    def __init__(self, stored: str | None = "A1", status: int = 401) -> None:
        self.stored = stored
        self.status = status
        self.run_id = ""
        self.trace_id = ""
        self.grpc_status = "16"
        self.lookups: list[tuple[str, str]] = []
        self.rng = SimpleNamespace(sample=lambda population, count: [])
        self.tenants = [
            Tenant(
                label,
                {"workspace_id": label},
                {
                    state: SecretText(f"fake-{label}-{state}")
                    for state in ("valid", "revoked", "expired")
                },
            )
            for label in ("A1", "A2", "B1", "B2")
        ]
        self.stack = SimpleNamespace(
            tenants=self.tenants,
            env={"ORRERY_E2E_AUTH_GRPC_PORT": "0", "ORRERY_E2E_GRPC_PORT": "0"},
        )

    def tenant(self, label: str) -> Tenant:
        return next(tenant for tenant in self.tenants if tenant.label == label)

    def key_headers(self, tenant: Tenant) -> dict[str, str]:
        return {"x-api-key": str(tenant.keys["valid"])}

    def port(self, local: bool) -> int:
        return 0

    def healthy(self) -> str | None:
        return None

    def identity(self, span: dict[str, Any]) -> None:
        # Data model 3.3: these ids come from the actual submitted wire body.
        self.run_id = str(UUID(hex=span["spanId"] + span["traceId"][16:]))
        self.trace_id = str(UUID(hex=span["traceId"]))

    def send(self, method: str, path: str, **kwargs: Any) -> Answer:
        if method == "POST":
            self.identity(kwargs["body"]["resourceSpans"][0]["scopeSpans"][0]["spans"][0])
            return Answer(self.status, {}, b"", 0)
        assert method == "GET"
        label = (
            "local-default"
            if kwargs.get("local")
            else next(t.label for t in self.tenants if self.key_headers(t) == kwargs["headers"])
        )
        self.lookups.append((label, path))
        found = label == self.stored and path == f"/api/v1/runs/{self.run_id}"
        return Answer(200 if found else 404, {}, b"{}", 0)

    def raw(self, local: bool, data: bytes) -> Answer:
        head, _, body = data.partition(b"\r\n\r\n")
        assert head.startswith(b"POST /v1/traces ")
        payload = json.loads(gzip.decompress(body))
        self.identity(payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0])
        return Answer(self.status, {}, b"", 0)

    def http2(self, *args: Any, **kwargs: Any) -> wire.Http2Answer:
        frame = args[4][0]
        request = ExportTraceServiceRequest.FromString(frame[5:])
        span = request.resource_spans[0].scope_spans[0].spans[0]
        self.identity({"traceId": span.trace_id.hex(), "spanId": span.span_id.hex()})
        return wire.Http2Answer(trailers={"grpc-status": self.grpc_status})


@pytest.mark.parametrize("transport", ["otlp", "ls-otlp"])
@pytest.mark.parametrize(
    "stored", [None, "A1", "B1", "local-default"], ids=["absent", "own", "foreign", "fallback"]
)
def test_refused_otlp_checks_the_emitted_run_in_every_workspace(
    monkeypatch: pytest.MonkeyPatch, transport: str, stored: str | None
) -> None:
    fixture = OtlpRound(stored)
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    probe = next(
        p
        for p in surfaces.revoked_expired(cast(Round, fixture))
        if p.name == f"ingest revoked {transport}"
    )
    claim = probe.run()
    assert fixture.run_id != fixture.trace_id
    assert {label for label, _ in fixture.lookups} == {"A1", "A2", "B1", "B2", "local-default"}
    assert all(path == f"/api/v1/runs/{fixture.run_id}" for _, path in fixture.lookups)
    assert (claim is None) is (stored is None)


@pytest.mark.parametrize(
    "stored", [None, "A1", "B1", "local-default"], ids=["absent", "own", "foreign", "fallback"]
)
def test_refused_grpc_checks_the_emitted_run_in_every_workspace(
    monkeypatch: pytest.MonkeyPatch, stored: str | None
) -> None:
    fixture = OtlpRound(stored)
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    monkeypatch.setattr(wire, "http2", fixture.http2)
    probes = surfaces.grpc_probes(cast(Round, fixture), "fake-worker-token")
    probe = next(p for p in probes["revoked-expired"] if p.name == "grpc revoked x-api-key")
    claim = probe.run()
    assert fixture.run_id != fixture.trace_id
    assert {label for label, _ in fixture.lookups} == {"A1", "A2", "B1", "B2", "local-default"}
    assert all(path == f"/api/v1/runs/{fixture.run_id}" for _, path in fixture.lookups)
    assert (claim is None) is (stored is None)


@pytest.mark.parametrize(
    ("stored", "status", "passes"),
    [("A1", 200, True), (None, 200, False), ("A1", 422, False)],
    ids=["valid-control", "acknowledged-but-missing", "refused-but-stored"],
)
def test_gzip_otlp_control_requires_200_and_its_stored_run(
    monkeypatch: pytest.MonkeyPatch, stored: str | None, status: int, passes: bool
) -> None:
    fixture = OtlpRound(stored, status)
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    probe = next(
        p for p in surfaces.hostile_ingest(cast(Round, fixture)) if p.name == "otlp json gzip"
    )
    claim = probe.run()
    assert (claim is None) is passes
    assert ("A1", f"/api/v1/runs/{fixture.run_id}") in fixture.lookups


@pytest.mark.parametrize("stored", ["A1", None, "B1", "local-default"])
def test_accepted_grpc_requires_storage_only_in_the_key_workspace(
    monkeypatch: pytest.MonkeyPatch, stored: str | None
) -> None:
    fixture = OtlpRound(stored)
    fixture.grpc_status = "0"
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    monkeypatch.setattr(wire, "http2", fixture.http2)
    probes = surfaces.grpc_probes(cast(Round, fixture), "fake-worker-token")
    probe = next(p for p in probes["other-tenant"] if p.name == "grpc A2 tenant header")
    claim = probe.run()
    assert (claim is None) is (stored == "A1")


@pytest.mark.parametrize("transport", ["otlp", "ls-otlp", "grpc", "gzip"])
def test_an_unavailable_storage_observation_never_passes(
    monkeypatch: pytest.MonkeyPatch, transport: str
) -> None:
    fixture = OtlpRound(None, 200 if transport == "gzip" else 401)
    original = fixture.send

    def unavailable(method: str, path: str, **kwargs: Any) -> Answer:
        if method == "GET":
            return Answer(503, {}, b"", 0)
        return original(method, path, **kwargs)

    monkeypatch.setattr(fixture, "send", unavailable)
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    monkeypatch.setattr(wire, "http2", fixture.http2)
    if transport == "grpc":
        probes = surfaces.grpc_probes(cast(Round, fixture), "fake-worker-token")["revoked-expired"]
        probe = next(p for p in probes if p.name == "grpc revoked x-api-key")
    elif transport == "gzip":
        probe = next(
            p for p in surfaces.hostile_ingest(cast(Round, fixture)) if p.name == "otlp json gzip"
        )
    else:
        probe = next(
            p
            for p in surfaces.revoked_expired(cast(Round, fixture))
            if p.name == f"ingest revoked {transport}"
        )
    with pytest.raises(RuntimeError, match="run observation answered 503"):
        probe.run()
