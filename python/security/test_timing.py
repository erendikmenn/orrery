"""Nightly X6 existence-timing probe; no claims from shared CI latency."""

from __future__ import annotations

import math
import random
import statistics
import time

import pytest

from security.stack import Stack
from security.test_isolation import CASES, build


def mann_whitney(left: list[float], right: list[float]) -> float:
    """Two-sided normal approximation with tie correction and continuity correction."""
    ordered = sorted((value, arm) for arm, samples in enumerate((left, right)) for value in samples)
    n, m = len(left), len(right)
    ranks = 0.0
    ties = 0
    index = 0
    while index < n + m:
        end = index + 1
        while end < n + m and ordered[end][0] == ordered[index][0]:
            end += 1
        rank = (index + 1 + end) / 2
        ranks += rank * sum(arm == 0 for _, arm in ordered[index:end])
        ties += (end - index) ** 3 - (end - index)
        index = end
    variance = n * m / 12 * ((n + m + 1) - ties / ((n + m) * (n + m - 1)))
    if variance <= 0:
        return 1.0
    difference = max(0, abs(ranks - n * (n + 1) / 2 - n * m / 2) - 0.5)
    return math.erfc(difference / math.sqrt(2 * variance))


def holm(values: list[float], alpha: float = 0.01) -> set[int]:
    rejected = set()
    for rank, (index, value) in enumerate(sorted(enumerate(values), key=lambda pair: pair[1])):
        if value > alpha / (len(values) - rank):
            break
        rejected.add(index)
    return rejected


def test_timing_statistics_ties_separation_and_holm() -> None:
    assert mann_whitney([1.0] * 20, [1.0] * 20) == 1
    assert mann_whitney(list(range(50)), list(range(100, 150))) < 0.00001
    assert holm([0.001, 0.006, 0.02]) == {0}
    assert holm([0.001, 0.004, 0.008]) == {0, 1, 2}


def test_nightly_foreign_ids_have_no_reproducible_timing_signal(
    request: pytest.FixtureRequest,
    stack: Stack,
) -> None:
    if not request.config.getoption("--security-timing"):
        pytest.skip("idle-machine nightly lane: just security timing")
    caller, victim = stack.tenants[0], stack.tenants[2]
    cases = [(op, param) for op, param in CASES if op.method == "GET"]

    def measure(index: int, seed: int) -> tuple[float, float]:
        op, param = cases[index]
        paths = [build(op, param, victim, absent)[0] for absent in (False, True)]
        for number in range(100):
            assert stack.request(caller, "GET", paths[number % 2]).status_code in (200, 404)
        samples: list[list[float]] = [[], []]
        order = [0, 1] * 500
        random.Random(seed).shuffle(order)
        for arm in order:
            started = time.perf_counter_ns()
            response = stack.request(caller, "GET", paths[arm])
            elapsed = (time.perf_counter_ns() - started) / 1_000_000
            assert response.status_code in (200, 404)
            samples[arm].append(elapsed)
        return mann_whitney(*samples), abs(
            statistics.median(samples[0]) - statistics.median(samples[1])
        )

    initial = [measure(index, index) for index in range(len(cases))]
    candidates = [index for index in holm([p for p, _ in initial]) if initial[index][1] > 2]
    confirmed = []
    for index in candidates:
        repeats = [measure(index, 10000 + index * 3 + run) for run in range(3)]
        if all(p < 0.01 / len(cases) and difference > 2 for p, difference in repeats):
            confirmed.append(cases[index][0].label + ":" + cases[index][1].name)
    assert not confirmed, confirmed
