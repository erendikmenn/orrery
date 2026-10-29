"""Median comparison cannot certify noisy, incomplete or incorrect runs."""

import copy
import sys
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from compare_robustness import compare, medians


def document() -> dict[str, Any]:
    return {
        "machine": "M4 Max / OrbStack",
        "configuration": {"scenario": "L-07", "clients": 64},
        "idle_passed": True,
        "correctness_passed": True,
        "repetitions": [
            {"throughput_ops_s": n, "p50_ms": 100, "p99_ms": 100} for n in (100, 10000, 101)
        ],
    }


def test_median_and_inclusive_ten_percent() -> None:
    before = document()
    assert medians(before)["throughput_ops_s"] == 101
    after = copy.deepcopy(before)
    for row in after["repetitions"]:
        row["p99_ms"] = 110
    assert compare(before, after)["within_ten_percent"]
    for row in after["repetitions"]:
        row["p99_ms"] = 110.01
    assert not compare(before, after)["within_ten_percent"]


@pytest.mark.parametrize("field", ["idle_passed", "correctness_passed"])
def test_failed_precondition_is_not_a_baseline(field: str) -> None:
    value = document()
    value[field] = False
    with pytest.raises(ValueError, match="must both pass"):
        medians(value)


def test_different_configuration_cannot_be_compared() -> None:
    before, after = document(), document()
    after["configuration"]["clients"] = 1
    with pytest.raises(ValueError, match="must match"):
        compare(before, after)


@pytest.mark.parametrize("count", [0, 1, 2, 4])
def test_exactly_three_repetitions(count: int) -> None:
    value = document()
    value["repetitions"] = value["repetitions"][:1] * count
    with pytest.raises(ValueError, match="three repetitions"):
        medians(value)
