"""Read-only idle evidence for RB X9; a busy machine cannot certify a baseline."""

from __future__ import annotations

import json
import os
import platform
import subprocess
from datetime import UTC, datetime
from typing import Any


def capture(args: list[str]) -> str:
    return subprocess.run(args, capture_output=True, text=True, check=True, timeout=20).stdout


def preflight() -> dict[str, Any]:
    result: dict[str, Any] = {
        "at": datetime.now(UTC).isoformat(),
        "machine": platform.platform(),
        "load_1m": os.getloadavg()[0],
        "failures": [],
    }
    if result["load_1m"] >= 2:
        result["failures"].append("one-minute load must be below 2")
    try:
        power = capture(["pmset", "-g", "batt"])
        result["ac_power"] = "AC Power" in power
        if not result["ac_power"]:
            result["failures"].append("AC power required")
        # Command names only: never inspect environment or potentially secret argv.
        commands = capture(["ps", "-axo", "comm="]).splitlines()
        result["build_processes"] = sum(
            command.rsplit("/", 1)[-1] in {"cargo", "rustc", "rustdoc"} for command in commands
        )
        if result["build_processes"]:
            result["failures"].append("build workflows must be idle")
        result["container_cpu"] = [
            json.loads(line)
            for line in capture(
                [
                    "docker",
                    "stats",
                    "--no-stream",
                    "--format",
                    '{"name":{{json .Name}},"cpu":{{json .CPUPerc}}}',
                ]
            ).splitlines()
        ]
        if any(
            float(row["cpu"].rstrip("%")) > 5
            for row in result["container_cpu"]
            if not row["name"].startswith("orrery-w5-")
        ):
            result["failures"].append("another compose project exceeds 5 percent CPU")
    except (OSError, subprocess.SubprocessError, ValueError):
        result["failures"].append("idle evidence incomplete")
    result["idle_passed"] = not result["failures"]
    return result


if __name__ == "__main__":
    evidence = preflight()
    print(json.dumps(evidence, indent=2))
    raise SystemExit(0 if evidence["idle_passed"] else 2)
