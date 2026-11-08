"""Run with: python3 -m unittest discover -s scripts/lib -p 'test_*.py'."""

# Keep this safety check runnable before installing the Python workspace.
# ruff: noqa: PT009

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import e2e_lane

ROOT = Path(__file__).parents[2]
DEFAULTS = [18484, 14317, 18485, 14318]
IN_LANE = "ORRERY_E2E_PORT=26484\nORRERY_E2E_GRPC_PORT=26317\n"
IN_LANE += "ORRERY_E2E_AUTH_PORT=26485\nORRERY_E2E_AUTH_GRPC_PORT=26318\n"


class LaneTests(unittest.TestCase):
    def test_the_defaults_are_the_default_lane(self) -> None:
        self.assertEqual(e2e_lane.outside("orrery", DEFAULTS), [])

    def test_a_lane_keeps_its_own_ports(self) -> None:
        self.assertEqual(e2e_lane.outside("orrery-w5", [26484, 26317, 26485, 26318]), [])

    def test_each_port_is_named_when_it_leaves(self) -> None:
        self.assertEqual(e2e_lane.outside("orrery-w5", DEFAULTS), list(e2e_lane.NAMES))
        self.assertEqual(
            e2e_lane.outside("orrery-w5", [26484, 26317, 27485, 26318]),
            ["ORRERY_E2E_AUTH_PORT"],
        )
        self.assertEqual(
            e2e_lane.outside("orrery-w5", [26484, 25317, 26485, 26318]),
            ["ORRERY_E2E_GRPC_PORT"],
        )

    def test_a_project_without_a_lane_has_none_to_leave(self) -> None:
        self.assertEqual(e2e_lane.outside("someone-else", DEFAULTS), [])


class ScriptTests(unittest.TestCase):
    """scripts/e2e.sh itself, in a copy whose docker only records that it was reached."""

    def run_script(self, deploy_env: str | None) -> tuple[subprocess.CompletedProcess[str], bool]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts/lib").mkdir(parents=True)
            (root / "deploy").mkdir()
            (root / "bin").mkdir()
            shutil.copy(ROOT / "scripts/e2e.sh", root / "scripts")
            shutil.copy(ROOT / "scripts/lib/e2e_lane.py", root / "scripts/lib")
            shutil.copy(ROOT / "deploy/ports.toml", root / "deploy")
            if deploy_env is not None:
                (root / "deploy/.env").write_text(deploy_env)
            docker = root / "bin/docker"
            docker.write_text('#!/bin/sh\ntouch "$(dirname "$0")/reached"\nexit 7\n')
            docker.chmod(0o755)
            result = subprocess.run(
                ["bash", str(root / "scripts/e2e.sh")],
                env={"PATH": f"{root / 'bin'}{os.pathsep}{os.environ['PATH']}"},
                capture_output=True,
                text=True,
                check=False,
            )
            return result, (root / "bin/reached").exists()

    def test_a_lane_without_its_ports_stops_before_any_container(self) -> None:
        result, reached = self.run_script("COMPOSE_PROJECT_NAME=orrery-w5\n")
        self.assertEqual(result.returncode, 1)
        self.assertFalse(reached)
        self.assertIn("ORRERY_E2E_AUTH_GRPC_PORT", result.stderr)
        self.assertIn("26000..26999", result.stderr)

    def test_a_lane_with_an_old_port_stops_before_any_container(self) -> None:
        env = f"COMPOSE_PROJECT_NAME=orrery-w5\n{IN_LANE}ORRERY_E2E_PORT=45484\n"
        result, reached = self.run_script(env)
        self.assertEqual(result.returncode, 1)
        self.assertFalse(reached)
        self.assertIn("ORRERY_E2E_PORT must be", result.stderr)

    def test_a_lane_with_its_ports_goes_on(self) -> None:
        result, reached = self.run_script(f"COMPOSE_PROJECT_NAME=orrery-w5\n{IN_LANE}")
        self.assertEqual(result.returncode, 7)
        self.assertTrue(reached)

    def test_the_default_run_goes_on(self) -> None:
        for deploy_env in (None, "ORRERY_CLICKHOUSE_HTTP_PORT=18123\n"):
            with self.subTest(deploy_env=deploy_env):
                result, reached = self.run_script(deploy_env)
                self.assertEqual(result.returncode, 7)
                self.assertTrue(reached)


if __name__ == "__main__":
    unittest.main()
