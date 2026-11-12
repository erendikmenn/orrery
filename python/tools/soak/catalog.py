"""Admission and bounded fault schedules for RB chaos catalog entries."""

from __future__ import annotations

import math
import tomllib
from pathlib import Path
from typing import Any

from .common import ROOT, Stack
from .scenarios import SCENARIOS

CATALOG = ROOT / "tests/robustness/chaos"
ACTIONS = {
    "stop",
    "pause",
    "kill",
    "proxy",
    "terminate",
    "cpu",
    "restart_loop",
    "shutdown_store_outage",
    "blocked",
    *SCENARIOS,
}


def read_scenario(name: str, directory: Path = CATALOG) -> dict[str, Any]:
    if name not in {path.stem for path in directory.glob("*.toml")}:
        raise ValueError("unknown chaos scenario")
    data = tomllib.loads((directory / (name + ".toml")).read_text())
    deadline = data["recovery_deadline_s"]
    if type(deadline) not in (int, float) or not math.isfinite(deadline) or not 0 < deadline <= 300:
        raise ValueError("numeric recovery deadline required")
    if data["id"] != name or data["fault"]["action"] not in ACTIONS:
        raise ValueError("invalid scenario identity or action")
    if data["fault"]["action"] not in ("blocked", *SCENARIOS) and data["fault"]["service"] not in {
        "clickhouse",
        "postgres",
        "s3",
        "ingest",
    }:
        raise ValueError("invalid fault service")
    if not data["expected_client_statuses"]:
        raise ValueError("explicit client status contract required")
    return data


class Fault:
    def __init__(self, stack: Stack, spec: dict[str, Any]) -> None:
        self.stack = stack
        self.spec = spec
        self.applied = False
        self.restarts = 0

    def apply(self) -> None:
        action, service = self.spec["action"], self.spec["service"]
        self.applied = True  # Restore even when an apply command times out.
        if action == "restart_loop":
            self.stack.command(["docker", "restart", "--time", "1", self.stack.container(service)])
            self.restarts = 1
        elif action == "shutdown_store_outage":
            self.stack.command(
                ["docker", "stop", "--time", "1", self.stack.container("clickhouse")]
            )
            self.stack.command(["docker", "stop", "--time", "25", self.stack.container(service)])
        elif action == "proxy":
            self.stack.fault(
                service + "-proxy",
                {k: v for k, v in self.spec.items() if k not in ("action", "service")},
            )
        else:
            identity = self.stack.container(service)
            command = {
                "stop": ["stop", "--time", "1"],
                "pause": ["pause"],
                "kill": ["kill", "--signal", "KILL"],
                "terminate": ["stop", "--time", "25"],
                "cpu": ["update", "--cpus", "0.5"],
            }[action]
            self.stack.command(["docker", *command, identity])

    def tick(self, elapsed: float) -> None:
        if (
            self.spec["action"] == "restart_loop"
            and self.restarts < 3
            and elapsed >= self.restarts * 40
        ):
            self.stack.command(
                ["docker", "restart", "--time", "1", self.stack.container(self.spec["service"])]
            )
            self.restarts += 1

    def restore(self) -> None:
        if not self.applied:
            return
        action, service = self.spec["action"], self.spec["service"]
        if action == "restart_loop":
            self.stack.command(["docker", "start", self.stack.container(service)])
        elif action == "shutdown_store_outage":
            self.stack.command(["docker", "start", self.stack.container("clickhouse")])
            self.stack.command(["docker", "start", self.stack.container(service)])
        elif action == "proxy":
            self.stack.fault(service + "-proxy", {})
        else:
            command = {
                "stop": ["start"],
                "pause": ["unpause"],
                "kill": ["start"],
                "terminate": ["start"],
                "cpu": ["update", "--cpus", "2"],
            }[action]
            self.stack.command(["docker", *command, self.stack.container(service)])
        self.applied = False
