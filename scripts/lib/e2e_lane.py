"""Refuse an e2e run whose listeners would leave its compose project's lane.

Usage: e2e_lane.py <http> <grpc> <auth http> <auth grpc>, the ports scripts/e2e.sh chose.
A project without a row in deploy/ports.toml has no lane to leave.
"""

from __future__ import annotations

import os
import sys
import tomllib
from pathlib import Path

LANES = tomllib.loads((Path(__file__).parents[2] / "deploy/ports.toml").read_text())["lanes"]
NAMES = (
    "ORRERY_E2E_PORT",
    "ORRERY_E2E_GRPC_PORT",
    "ORRERY_E2E_AUTH_PORT",
    "ORRERY_E2E_AUTH_GRPC_PORT",
)


def outside(project: str, ports: list[int]) -> list[str]:
    """The variables whose port sits outside `project`'s lane."""
    if project not in LANES:
        return []
    lower, upper = LANES[project]["ports"]
    return [name for name, port in zip(NAMES, ports, strict=True) if not lower <= port <= upper]


def main(arguments: list[str]) -> int:
    project = os.environ.get("COMPOSE_PROJECT_NAME") or "orrery"
    names = outside(project, [int(port) for port in arguments])
    if names:
        lower, upper = LANES[project]["ports"]
        print(
            f"e2e: {', '.join(names)} must be in {project}'s lane {lower}..{upper}: "
            "set them in deploy/.env (docs/testing/port-lanes.md)",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
