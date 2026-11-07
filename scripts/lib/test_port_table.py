"""Run with: python3 -m unittest discover -s scripts/lib -p 'test_*.py'."""

# Keep this safety check runnable before installing the Python workspace.
# ruff: noqa: PT009

from __future__ import annotations

import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[2]
TABLE = tomllib.loads((ROOT / "deploy/ports.toml").read_text())
LANES = {name: tuple(lane["ports"]) for name, lane in TABLE["lanes"].items()}
FLOOR = TABLE["ephemeral_floor"]
RANGE_FILE = Path("/proc/sys/net/ipv4/ip_local_port_range")

SCANNED = ("scripts", "deploy", "harness", "python", "js")
SUFFIXES = {".py", ".sh", ".yml", ".yaml", ".rs", ".mjs", ".ts"}
SKIPPED = {".venv", "node_modules", "target", ".campaign", "__pycache__"}
LITERAL = re.compile(r"(?:127\.0\.0\.1|0\.0\.0\.0|localhost):(\d{5})\b|_PORT\W{1,6}(\d{5})\b")
# Numbers that never reach a bind: Docker's error text, a URL the egress policy refuses,
# and an old lane port the preflight must refuse.
NEVER_BOUND = {
    ("python/security/test_preflight.py", 44484),
    ("python/tools/tests/test_robustness.py", 36878),
    ("python/e2e/tests/test_acceptance_auth_cli.py", 42499),
    ("python/e2e/tests/test_acceptance_limits.py", 42499),
}


def literals() -> set[tuple[str, int]]:
    """Every host port written out in the trees that start processes."""
    found = set()
    for top in SCANNED:
        for path in (ROOT / top).rglob("*"):
            if path.suffix not in SUFFIXES or SKIPPED & set(path.parts) or not path.is_file():
                continue
            relative = path.relative_to(ROOT).as_posix()
            if relative == "scripts/lib/test_campaign_guard.py":
                continue  # Holds out-of-range ports to prove the guard refuses them.
            for match in LITERAL.finditer(path.read_text(errors="ignore")):
                found.add((relative, int(match[1] or match[2])))
    return found


class PortTableTests(unittest.TestCase):
    def test_ranges_are_ordered_and_do_not_overlap(self) -> None:
        ranges = sorted(LANES.values())
        for lower, upper in ranges:
            self.assertLessEqual(lower, upper)
        for (_, upper), (lower, _) in zip(ranges, ranges[1:], strict=False):
            self.assertLess(upper, lower)

    def test_every_lane_is_below_the_linux_and_macos_ephemeral_ranges(self) -> None:
        self.assertEqual(FLOOR, 32768)
        self.assertLess(FLOOR, 49152)
        self.assertLess(max(upper for _, upper in LANES.values()), FLOOR)

    @unittest.skipUnless(RANGE_FILE.exists(), "needs the Linux ephemeral port setting")
    def test_every_lane_is_below_this_hosts_ephemeral_range(self) -> None:
        first = int(RANGE_FILE.read_text().split()[0])
        self.assertLess(max(upper for _, upper in LANES.values()), first)

    def test_a_fixed_port_sits_in_a_lane(self) -> None:
        for name, port in TABLE["fixed"].items():
            with self.subTest(name=name):
                self.assertTrue(any(lower <= port <= upper for lower, upper in LANES.values()))

    def test_fixed_ports_match_the_code_that_binds_them(self) -> None:
        fixed = TABLE["fixed"]
        runner = (ROOT / "python/lab/orrery_lab/runner.py").read_text()
        self.assertIn(f'"ORRERY_LAB_PROVIDER_PORT", "{fixed["lab-provider-gateway"]}"', runner)
        proxy = (ROOT / "deploy/test/proxy.sh").read_text()
        self.assertIn(f"--listen 0.0.0.0:{fixed['faultproxy-listen']}", proxy)
        self.assertIn(f"--control 127.0.0.1:{fixed['faultproxy-control']}", proxy)

    def test_the_shell_guards_name_their_lanes(self) -> None:
        lower, upper = LANES["orrery-w6"]
        lab = (ROOT / "scripts/lab.sh").read_text()
        self.assertIn(f"^{str(lower)[:2]}[0-9]{{3}}$", lab)
        self.assertIn(f"{lower}-{upper}", lab)
        lower, upper = LANES["orrery-w4"]
        fallback = (ROOT / "scripts/security.sh").read_text().split("<<'PY'")[1].split("PY\n")[0]
        ports = [int(port) for port in re.findall(r"\b\d{5}\b", fallback)]
        ports = [port for port in ports if port not in (18123, 19000, 15432, 18333)]
        self.assertEqual(len(ports), 8)
        self.assertTrue(all(lower <= port <= upper for port in ports))

    def test_no_host_port_is_written_at_or_above_the_floor(self) -> None:
        high = {(path, port) for path, port in literals() if port >= FLOOR}
        self.assertEqual(high - NEVER_BOUND, set())
        self.assertEqual(NEVER_BOUND - high, set(), "an entry here no longer has a literal")


if __name__ == "__main__":
    unittest.main()
