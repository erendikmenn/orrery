"""Compare matching median-of-three load cells; reject uncertified observations.

Usage: uv run --directory python python tools/compare_robustness.py baseline.json current.json
Each document has machine, configuration, idle_passed, correctness_passed and
three repetitions containing throughput_ops_s, p50_ms and p99_ms. No failed
correctness run or busy-host measurement can establish a performance baseline.
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
from pathlib import Path
from typing import Any

METRICS = ("throughput_ops_s", "p50_ms", "p99_ms")


def medians(document: dict[str, Any]) -> dict[str, float]:
    if document.get("idle_passed") is not True or document.get("correctness_passed") is not True:
        raise ValueError("idle precheck and correctness audit must both pass")
    repetitions = document["repetitions"]
    if len(repetitions) != 3:
        raise ValueError("exactly three repetitions required")
    result = {}
    for metric in METRICS:
        values = [row[metric] for row in repetitions]
        if any(type(v) not in (int, float) or not math.isfinite(v) or v <= 0 for v in values):
            raise ValueError("finite positive measurements required")
        result[metric] = float(statistics.median(values))
    return result


def compare(baseline: dict[str, Any], current: dict[str, Any]) -> dict[str, Any]:
    for key in ("machine", "configuration"):
        if not baseline.get(key) or baseline[key] != current.get(key):
            raise ValueError("baseline machine and workload configuration must match")
    before, after = medians(baseline), medians(current)
    changes = {metric: (after[metric] / before[metric] - 1) * 100 for metric in METRICS}
    return {
        "baseline_medians": before,
        "current_medians": after,
        "change_percent": changes,
        "within_ten_percent": all(abs(value) <= 10 + 1e-9 for value in changes.values()),
        "release_gate": "requires two consecutive nightly results; one comparison is insufficient",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    try:
        result = compare(
            json.loads(args.baseline.read_text()), json.loads(args.current.read_text())
        )
    except (ValueError, KeyError, TypeError) as error:
        parser.exit(2, f"comparison refused: {error}\n")
    print(json.dumps(result, indent=2))
    return 0 if result["within_ten_percent"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
