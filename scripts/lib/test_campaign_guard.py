"""Run with: python3 -m unittest discover -s scripts/lib -p 'test_*.py'."""

# Keep this safety check runnable before installing the Python workspace.
# ruff: noqa: PT009, PT027

from __future__ import annotations

import os
import socket
import subprocess
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import campaign_guard as guard

RANGE_FILE = Path("/proc/sys/net/ipv4/ip_local_port_range")


class CampaignGuardTests(unittest.TestCase):
    def test_project_isolation(self) -> None:
        guard.check_project("orrery-campaign-chaos-1")
        for project in ("orrery", "", "other", "orrery-campaign", "orrery-campaign-a-b"):
            with self.subTest(project=project), self.assertRaises(guard.GuardError):
                guard.check_project(project)

    def test_assigned_worktree_uses_only_its_reserved_range(self) -> None:
        guard.check_project("orrery-w5")
        ports = guard.allocate_ports({"COMPOSE_PROJECT_NAME": "orrery-w5"})
        self.assertTrue(all(26000 <= port <= 26999 for port in ports))
        with self.assertRaises(guard.GuardError):
            guard.allocate_ports({"COMPOSE_PROJECT_NAME": "orrery-w5", "ORRERY_HTTP_PORT": "30001"})
        with self.assertRaises(guard.GuardError):
            guard.allocate_ports({"COMPOSE_PROJECT_NAME": "orrery-w5", "ORRERY_HTTP_PORT": "45001"})
        with self.assertRaises(guard.GuardError):
            guard.allocate_ports({"ORRERY_HTTP_PORT": "26001"})
        with self.assertRaises(guard.GuardError):
            guard.check_project("orrery-w6")

    def test_disk_floor_is_inclusive(self) -> None:
        with patch(
            "campaign_guard.shutil.disk_usage", return_value=SimpleNamespace(free=80 * 1024**3)
        ):
            guard.check_disk(Path.cwd())
        with (
            patch(
                "campaign_guard.shutil.disk_usage",
                return_value=SimpleNamespace(free=80 * 1024**3 - 1),
            ),
            self.assertRaisesRegex(guard.GuardError, "80 GiB"),
        ):
            guard.check_disk(Path.cwd())

    def test_allocations_are_distinct_and_in_range(self) -> None:
        ports = guard.allocate_ports({})
        self.assertEqual(len(ports), len(guard.PORT_VARIABLES))
        self.assertEqual(len(ports), len(set(ports)))
        self.assertTrue(all(30000 <= port <= 32767 for port in ports))

    def test_campaign_ports_stay_out_of_the_linux_ephemeral_range(self) -> None:
        # A host process can bind an ephemeral port while a run has it unpublished.
        self.assertLess(guard.CAMPAIGN_PORTS[1], 32768)
        for _ in range(50):
            self.assertLess(max(guard.allocate_ports({})), 32768)
        with self.assertRaises(guard.GuardError):
            guard.allocate_ports({"ORRERY_HTTP_PORT": "32768"})
        with self.assertRaises(guard.GuardError):
            guard.allocate_ports({"ORRERY_CAMPAIGN_REQUIRED_PORTS": "39999"})

    @unittest.skipUnless(RANGE_FILE.exists(), "needs the Linux ephemeral port setting")
    def test_campaign_ports_stay_out_of_this_hosts_ephemeral_range(self) -> None:
        first = int(RANGE_FILE.read_text().split()[0])
        self.assertLess(guard.CAMPAIGN_PORTS[1], first)
        self.assertLess(guard.ASSIGNED_PORTS[1], first)

    def test_busy_port_is_rejected(self) -> None:
        selected = guard.allocate_ports({})[0]
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", selected))
            listener.listen()
            with self.assertRaisesRegex(guard.GuardError, "unavailable"):
                guard.allocate_ports({"ORRERY_HTTP_PORT": str(selected)})
            with self.assertRaisesRegex(guard.GuardError, "unavailable"):
                guard.allocate_ports({"ORRERY_CAMPAIGN_REQUIRED_PORTS": str(selected)})
        with socket.socket() as wildcard:
            wildcard.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            wildcard.bind(("0.0.0.0", selected))
            wildcard.listen()
            with self.assertRaisesRegex(guard.GuardError, "unavailable"):
                guard.allocate_ports({"ORRERY_HTTP_PORT": str(selected)})

    def stack_ports(self) -> dict[str, str]:
        ports = guard.allocate_ports({})
        return dict(zip(guard.PORT_VARIABLES, map(str, ports), strict=True))

    def leave_time_wait(self, port: int) -> None:
        """A finished server's trace on `port`; the plain bind must fail on it."""
        with socket.socket() as listener:
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind(("127.0.0.1", port))
            listener.listen()
            client = socket.create_connection(("127.0.0.1", port))
            accepted, _ = listener.accept()
            accepted.close()  # The closing side keeps the TIME-WAIT socket, on `port`.
            self.assertEqual(client.recv(1), b"")
            client.close()
        with socket.socket() as plain, self.assertRaisesRegex(OSError, "in use"):
            plain.bind(("0.0.0.0", port))

    def test_released_accepts_time_wait_of_accepted_connections(self) -> None:
        env = self.stack_ports()
        self.leave_time_wait(int(env["ORRERY_HTTP_PORT"]))
        guard.check_released(env)

    def test_a_rerun_passes_over_the_time_wait_on_its_required_ports(self) -> None:
        env = self.stack_ports()
        self.leave_time_wait(int(env["ORRERY_HTTP_PORT"]))
        self.assertEqual(
            guard.allocate_ports(env), [int(env[name]) for name in guard.PORT_VARIABLES]
        )
        extra = guard.allocate_ports({})[0]
        self.leave_time_wait(extra)
        guard.allocate_ports({"ORRERY_CAMPAIGN_REQUIRED_PORTS": str(extra)})

    def test_a_listener_is_refused_where_the_bind_alone_would_pass_it(self) -> None:
        # A BSD stack lets the wildcard bind sit beside a 127.0.0.1 listener; Linux cannot.
        env = self.stack_ports()
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", int(env["ORRERY_S3_PORT"])))
            listener.listen()
            with patch("socket.socket.bind"):
                with self.assertRaisesRegex(guard.GuardError, "ORRERY_S3_PORT is unavailable"):
                    guard.allocate_ports(env)
                with self.assertRaisesRegex(guard.GuardError, "ORRERY_S3_PORT is unavailable"):
                    guard.check_released(env)

    def test_released_refuses_a_live_listener(self) -> None:
        env = self.stack_ports()
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", int(env["ORRERY_S3_PORT"])))
            listener.listen()
            with self.assertRaisesRegex(guard.GuardError, "ORRERY_S3_PORT is unavailable"):
                guard.check_released(env)

    def test_released_needs_every_port_in_range(self) -> None:
        env = self.stack_ports()
        with self.assertRaises(guard.GuardError):
            guard.check_released({**env, "ORRERY_S3_PORT": ""})
        with self.assertRaises(guard.GuardError):
            guard.check_released({**env, "ORRERY_S3_PORT": "39999"})

    def test_a_low_disk_does_not_fail_a_released_check(self) -> None:
        env = {"COMPOSE_PROJECT_NAME": "orrery-campaign-test-1", **self.stack_ports()}
        with (
            patch.dict(os.environ, env),
            patch("campaign_guard.shutil.disk_usage", return_value=SimpleNamespace(free=0)),
        ):
            self.assertEqual(guard.main(["--released"]), 0)
            self.assertEqual(guard.main([]), 1)

    def test_invalid_and_duplicate_ports_are_rejected(self) -> None:
        for value in ("18123", "0", "32768", "40000", "-1", "30e3", "bad", "\uff13\uff10\uff10\uff10\uff10"):
            with self.subTest(value=value), self.assertRaises(guard.GuardError):
                guard.allocate_ports({"ORRERY_HTTP_PORT": value})
        selected = str(guard.allocate_ports({})[0])
        with self.assertRaisesRegex(guard.GuardError, "distinct"):
            guard.allocate_ports({"ORRERY_HTTP_PORT": selected, "ORRERY_GRPC_PORT": selected})

    def test_host_urls_cannot_escape_checked_stack(self) -> None:
        ports = [30001, 30002, 30003, 30004, 30005, 30006]
        guard.check_urls({"ORRERY_DATABASE_URL": "postgres://test@127.0.0.1:30005/test"}, ports)
        for url in (
            "postgres://127.0.0.1:15432/orrery",
            "postgres://remote:30005/db",
            "http://[bad",
        ):
            with self.subTest(url=url), self.assertRaises(guard.GuardError) as caught:
                guard.check_urls({"ORRERY_DATABASE_URL": url}, ports)
            self.assertNotIn(url, str(caught.exception))

    def test_shell_refuses_shared_project_without_output(self) -> None:
        script = Path(__file__).with_name("campaign-guard.sh")
        result = subprocess.run(
            ["bash", str(script)],
            env={"PATH": os.defpath + ":/opt/homebrew/bin", "COMPOSE_PROJECT_NAME": "orrery"},
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("COMPOSE_PROJECT_NAME", result.stderr)


if __name__ == "__main__":
    unittest.main()
