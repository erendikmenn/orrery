"""Ports a test takes for its own processes come from the stack's lane, not the kernel's."""

from __future__ import annotations

import socket

import pytest

from orrery_e2e.acceptance import free_ports

LANE = "http://127.0.0.1:26484"


def test_free_ports_are_distinct_and_in_the_upper_half_of_the_lane(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ORRERY_E2E_ENDPOINT", LANE)
    for _ in range(50):
        first, second = free_ports()
        assert first != second
        assert 26500 <= first <= 26999
        assert 26500 <= second <= 26999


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
        with pytest.raises(AssertionError, match=r"26500\.\.26999"):
            free_ports(1)
