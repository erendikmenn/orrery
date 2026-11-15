"""The red-team worker revocation probe must reach the revoked lease's heartbeat."""

from __future__ import annotations

import time
from types import SimpleNamespace
from typing import Any, cast

import pytest

from security.redteam import surfaces
from security.redteam.core import Answer, Probe, Round
from security.stack import Tenant


class TokenRound:
    """A recording CLI/client fixture, with the CLI's documented items envelope."""

    def __init__(self, status: int = 401, listing: str = "present") -> None:
        self.status = status
        self.listing = listing
        self.token_name = ""
        self.revoked: list[str] = []
        self.heartbeats: list[tuple[str, str, dict[str, Any]]] = []
        # Other probes' sampled operations are irrelevant to this one.
        self.rng = SimpleNamespace(sample=lambda population, count: [])
        self.stack = self

    def tenant(self, label: str) -> Tenant:
        return Tenant(label, {})

    def key_headers(self, tenant: Tenant) -> dict[str, str]:
        return {"x-api-key": "fake-api-key"}

    def worker_token(self, name: str) -> str:
        self.token_name = name
        return "fake-worker-token"

    def job(self, tenant: Tenant, grants: dict[str, Any]) -> str:
        return "test-kind"

    def lease(self, token: str, kind: str, worker_id: str) -> dict[str, Any]:
        return {"id": "test-job", "attempts": 7, "job_key": "fake-job-key"}

    def admin(self, command: str, *args: str) -> dict[str, Any]:
        if command == "list-worker-tokens":
            items = [{"id": "older-token", "name": "rt-temp"}]
            if self.listing != "missing":
                items.append({"id": "new-token", "name": self.token_name})
            if self.listing == "ambiguous":
                items.append({"id": "duplicate-token", "name": self.token_name})
            return {"items": items}
        assert command == "revoke-worker-token"
        assert args[0] == "--id"
        self.revoked.append(args[1])
        return {}

    def send(self, method: str, path: str, **kwargs: Any) -> Answer:
        self.heartbeats.append((method, path, kwargs))
        return Answer(self.status, {}, b"", 0)


def revocation_probe(fixture: TokenRound, monkeypatch: pytest.MonkeyPatch) -> Probe:
    monkeypatch.setattr(time, "sleep", lambda seconds: None)
    return next(
        probe
        for probe in surfaces.worker_token(cast(Round, fixture), "fake-owner-token")
        if probe.name == "revoked mid-lease"
    )


@pytest.mark.parametrize("status", [401, 200], ids=["refused", "still-accepted"])
def test_revocation_checks_the_new_tokens_lease(
    monkeypatch: pytest.MonkeyPatch, status: int
) -> None:
    fixture = TokenRound(status=status)
    claim = revocation_probe(fixture, monkeypatch).run()
    assert fixture.revoked == ["new-token"]
    assert fixture.token_name.startswith("rt-temp-")
    assert len(fixture.heartbeats) == 1
    method, path, kwargs = fixture.heartbeats[0]
    assert (method, path) == ("POST", "/api/v1/worker/jobs/test-job/heartbeat")
    assert kwargs["body"] == {"worker_id": "rt-temp", "attempt": 7}
    if status == 401:
        assert claim is None
    else:
        assert claim == "a revoked worker token's heartbeat answered 200"


@pytest.mark.parametrize("listing", ["missing", "ambiguous"])
def test_revocation_setup_cannot_silently_pass(
    monkeypatch: pytest.MonkeyPatch, listing: str
) -> None:
    fixture = TokenRound(listing=listing)
    probe = revocation_probe(fixture, monkeypatch)
    with pytest.raises(RuntimeError, match="new worker token missing or ambiguous"):
        probe.run()
    assert fixture.revoked == []
    assert fixture.heartbeats == []
