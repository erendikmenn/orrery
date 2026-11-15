"""A price-isolation round needs a working, correctly priced owner control."""

from __future__ import annotations

import json
from typing import Any, cast

import pytest

from security.redteam import surfaces
from security.redteam.core import Answer, Round
from security.stack import Tenant


class Clock:
    def __init__(self) -> None:
        self.now = 0.0

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


class PriceRound:
    def __init__(self, owner: list[float | None], foreign: str | None, read_status: int) -> None:
        self.owner = list(owner)
        self.foreign = foreign
        self.read_status = read_status
        self.compared: list[str] = []

    def tenant(self, label: str) -> Tenant:
        return Tenant(label, {})

    def key_headers(self, tenant: Tenant) -> dict[str, str]:
        return {"x-api-key": tenant.label}

    def send(self, method: str, path: str, **kwargs: Any) -> Answer:
        if path == "/api/v1/model-prices":
            return Answer(201, {}, b"{}", 0)
        if method == "POST":
            return Answer(202, {}, b"", 0)
        label = kwargs["headers"]["x-api-key"]
        if label == "A1":
            if self.read_status != 200:
                return Answer(self.read_status, {}, b"{}", 0)
            cost = self.owner.pop(0) if len(self.owner) > 1 else self.owner[0]
        else:
            self.compared.append(label)
            cost = 2 if label == self.foreign else None
        return Answer(200, {}, json.dumps({"total_cost": cost}).encode(), 0)


@pytest.mark.parametrize(
    ("owner", "foreign", "read_status", "passes"),
    [
        ([2], None, 200, True),
        ([None, 2], None, 200, True),
        ([None], None, 200, False),
        ([0], None, 200, False),
        ([2], None, 503, False),
        ([2], "A2", 200, False),
        ([2], "B1", 200, False),
    ],
    ids=[
        "priced",
        "cache-refresh",
        "never-priced",
        "wrong-price",
        "unavailable",
        "same-org",
        "other-org",
    ],
)
def test_price_isolation_requires_its_owner_control(
    monkeypatch: pytest.MonkeyPatch,
    owner: list[float | None],
    foreign: str | None,
    read_status: int,
    passes: bool,
) -> None:
    fixture = PriceRound(owner, foreign, read_status)
    clock = Clock()
    monkeypatch.setattr(surfaces, "time", clock)
    claim = surfaces.workspace_price_isolation(cast(Round, fixture))
    assert (claim is None) is passes
    assert clock.now <= 40
    if owner == [None]:
        assert clock.now == 40
    if owner in ([None], [0]) or read_status != 200:
        assert claim is not None
        assert "positive control" in claim
        assert fixture.compared == []
    elif passes:
        assert fixture.compared == ["A2", "B1"]
    else:
        assert foreign is not None
        assert claim is not None
        assert foreign in claim
