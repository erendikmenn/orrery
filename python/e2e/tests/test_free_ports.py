"""Ports a test takes for its own processes come from the stack's lane, not the kernel's."""

from __future__ import annotations

import socket
import tomllib
from pathlib import Path

import pytest

from orrery_e2e.acceptance import free_ports

# Plain pytest binds these ports in every worktree, so they sit in a lane no stack runs on.
PORT = 20484
LANE = f"http://127.0.0.1:{PORT}"


def test_the_lane_these_tests_bind_belongs_to_no_stack() -> None:
    table = tomllib.loads((Path(__file__).parents[3] / "deploy/ports.toml").read_text())
    [owner] = [
        lane["owner"]
        for lane in table["lanes"].values()
        if lane["ports"][0] <= PORT <= lane["ports"][1]
    ]
    assert owner.startswith("unassigned")


def test_free_ports_are_distinct_and_in_the_upper_half_of_the_lane(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ORRERY_E2E_ENDPOINT", LANE)
    for _ in range(50):
        first, second = free_ports()
        assert first != second
        assert 20500 <= first <= 20999
        assert 20500 <= second <= 20999


def test_free_ports_pass_over_a_port_with_a_listener(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_E2E_ENDPOINT", LANE)
    [taken, free] = free_ports()
    monkeypatch.setattr("random.sample", lambda *_: [taken, free])
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", taken))
        listener.listen()
        assert free_ports(1) == [free]


def test_free_ports_name_a_lane_with_nothing_left(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_E2E_ENDPOINT", LANE)
    [taken] = free_ports(1)
    monkeypatch.setattr("random.sample", lambda *_: [taken])
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", taken))
        listener.listen()
        with pytest.raises(AssertionError, match=r"20500\.\.20999"):
            free_ports(1)
