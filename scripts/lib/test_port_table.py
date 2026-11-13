"""Run with: python3 -m unittest discover -s scripts/lib -p 'test_*.py'."""

# Keep this safety check runnable before installing the Python workspace.
# ruff: noqa: PT009

from __future__ import annotations

import re
import subprocess
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[2]
TABLE = tomllib.loads((ROOT / "deploy/ports.toml").read_text())
LANES = {name: tuple(lane["ports"]) for name, lane in TABLE["lanes"].items()}
FLOOR = TABLE["ephemeral_floor"]
RANGE_FILE = Path("/proc/sys/net/ipv4/ip_local_port_range")

# What starts a process, in every tracked and new file. Documents are history, and the
# oracle's verification records hold measured numbers.
SCANNED = ("scripts", "deploy", "harness", "python", "js", "crates", "ui", ".github", "justfile")
SKIPPED_SUFFIXES = {".md", ".lock"}
SKIPPED_NAMES = {"pnpm-lock.yaml"}
SKIPPED_TREES = ("python/oracle/verification/",)
# Any five digits on their own, so a port is seen however it is written: a tuple, a default,
# a compose publish, a host in a URL, /dev/tcp/host/port. Glued to a word it is not seen.
NUMBER = re.compile(r"(?<![\w.])\d{5}(?!\w|\.\d)")
# Numbers at or above the floor that never reach a bind. A new entry needs that reason.
NOT_A_PORT = {
    # Docker's error text, and URLs, addresses and arguments only parsed, refused or faked.
    "crates/orrery-api/tests/acceptance_credentials.rs": {42499},
    "crates/orrery-server/src/admission.rs": {41484, 41485, 41486},
    "crates/orrery-server/src/config.rs": {36500, 36501, 41486, 60000},
    "crates/orrery-server/src/lib.rs": {41484},
    "crates/orrery-server/tests/security_limits.rs": {40000, 44484},
    "python/e2e/tests/test_acceptance_auth_cli.py": {42499},
    "python/e2e/tests/test_acceptance_limits.py": {42499},
    "python/tools/tests/test_chaos_catalog.py": {45001},
    "python/tools/tests/test_robustness.py": {36878},
    # The tails of the CVE identifiers the OSV gate accepts.
    "python/tools/audit_dependencies.py": {45829, 45830, 45831, 45833},
    # Old and out-of-range ports the guards must refuse, and the table's own bounds.
    "deploy/ports.toml": {32768, 49152, 60999, 65535},
    "python/security/test_preflight.py": {44484},
    "scripts/lib/campaign_guard.py": {32768},
    "scripts/lib/test_campaign_guard.py": {32768, 39999, 40000, 45001},
    "scripts/lib/test_e2e_lane.py": {45484},
    "python/reality/tests/test_stack.py": {48999},
    # Sizes, counts, durations, offsets, names and SQLSTATE codes.
    "crates/orrery-api/benches/datasets.rs": {50000},
    "crates/orrery-api/tests/acceptance_worker.rs": {65528, 65529},
    "crates/orrery-api/tests/error_payloads.rs": {65535},
    "crates/orrery-api/tests/numeric_payloads.rs": {65535},
    "crates/orrery-meta/src/error.rs": {40001},
    "crates/orrery-meta/tests/restart_errors.rs": {53300},
    "crates/orrery-queue/src/calls.rs": {40001},
    "crates/orrery-queue/tests/settlement.rs": {40001},
    "crates/orrery-storage/tests/clickhouse_schema.rs": {54321},
    "crates/orrery-storage/tests/security_limits.rs": {50000, 50001},
    "python/oracle/live/src/orrery_oracle_live/machine.py": {35000},
    "python/oracle/src/orrery_oracle/model/rollup.py": {50000},
    "python/oracle/tests/unit/test_offload.py": {65535},
    "python/security/redteam/content.py": {50000},
    "python/security/redteam/sandbox.py": {50000},
    "python/security/test_scenarios.py": {60000},
    "python/tools/soak/run.py": {45000},
    "python/tools/tests/test_lab_budget.py": {50000},
    "scripts/security.sh": {40000},
    # Token counts the real-traffic corpus recorded.
    "crates/orrery-ingest/fixtures/otlp/codex.json": {46848, 53840, 54044},
    "python/reality/corpus/big-output-luna/langsmith.expected.json": {55921},
    "python/reality/corpus/big-output-luna/otel.expected.json": {55921},
    "python/reality/corpus/cannot-fix-terra/langsmith.expected.json": {36347},
    "python/reality/corpus/cannot-fix-terra/otel.expected.json": {36347},
    "python/reality/corpus/hostile-luna/langsmith.expected.json": {35033},
    "python/reality/corpus/hostile-luna/otel.expected.json": {35033},
    "python/reality/corpus/killed-terra/langsmith.expected.json": {36285},
    "python/reality/corpus/turkish-terra/langsmith.expected.json": {36303},
    "python/reality/corpus/turkish-terra/otel.expected.json": {36303},
    "python/reality/samples/codex-terra-stream.jsonl": {48640, 55659},
    # A corpus's accepted age in days, a text length, a table's rows, a search query.
    "python/reality/src/orrery_reality/stack.py": {36500},
    "scripts/e2e.sh": {36500},
    "python/reality/tests/test_twin.py": {35000},
    "ui/src/design/data-table.test.tsx": {50000, 50002},
    "ui/src/features/traces/search.ts": {48213},
    "ui/src/features/traces/search.test.ts": {48213},
    "ui/src/features/traces/traces-page.test.tsx": {48213},
}


def high_numbers(text: str) -> set[int]:
    """Every number in `text` that could be a port at or above the floor."""
    return {int(number) for number in NUMBER.findall(text) if FLOOR <= int(number) <= 65535}


def scanned_files() -> list[str]:
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *SCANNED],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    return [
        name
        for name in listed.split("\0")
        if name
        and name != Path(__file__).relative_to(ROOT).as_posix()  # Holds the examples.
        and Path(name).suffix not in SKIPPED_SUFFIXES
        and Path(name).name not in SKIPPED_NAMES
        and not name.startswith(SKIPPED_TREES)
    ]


def high_numbers_in_the_tree() -> dict[str, set[int]]:
    found = {}
    for name in scanned_files():
        try:
            text = (ROOT / name).read_text()
        except (UnicodeDecodeError, FileNotFoundError):
            continue  # A binary fixture, or a tracked file deleted in this working tree.
        if numbers := high_numbers(text):
            found[name] = numbers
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
        self.assertIn(f"/dev/tcp/127.0.0.1/{fixed['faultproxy-control']}", proxy)
        harness = (ROOT / "harness/orrery-faultproxy/src/main.rs").read_text()
        self.assertIn(f'default_value = "127.0.0.1:{fixed["faultproxy-listen"]}"', harness)
        self.assertIn(f'default_value = "127.0.0.1:{fixed["faultproxy-control"]}"', harness)

    def test_the_chaos_overlay_reaches_the_proxy_where_it_listens(self) -> None:
        overlay = (ROOT / "deploy/test/chaos.yml").read_text()
        links = re.findall(r"[\w-]+-proxy:(\d+)", overlay)
        self.assertEqual(len(links), 3)
        self.assertEqual(set(links), {str(TABLE["fixed"]["faultproxy-listen"])})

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

    def test_the_reality_stack_and_browser_test_read_their_lanes(self) -> None:
        stack = (ROOT / "python/reality/src/orrery_reality/stack.py").read_text()
        self.assertIn('"deploy/ports.toml"', stack)
        self.assertIn('PROJECT = "orrery-w8"', stack)
        self.assertIn("orrery-w8", LANES)
        browser = (ROOT / "scripts/ui-e2e.sh").read_text()
        self.assertIn("deploy/ports.toml", browser)
        self.assertIn(":-orrery-uiw}", browser)
        self.assertIn("orrery-uiw", LANES)

    def test_the_scan_sees_a_port_however_it_is_written(self) -> None:
        for text in (
            'ThreadingHTTPServer(("0.0.0.0", 44487), Bridge)',
            "port: int = 44487",
            'ports: ["44487:8123"]',
            "ORRERY_CLICKHOUSE_URL: http://clickhouse-proxy:44487",
            "exec 3<>/dev/tcp/127.0.0.1/44487",
            "--listen 0.0.0.0:44487 --other",
            "ORRERY_E2E_PORT=44487",
            'PORT = "44487"',
            "http://[::1]:44487/.",
        ):
            with self.subTest(text=text):
                self.assertEqual(high_numbers(text), {44487})

    def test_the_scan_leaves_what_cannot_be_a_port(self) -> None:
        for text in ("31999", "65536", "0.44487", "44487.5", "a44487", "44487a", "444870"):
            with self.subTest(text=text):
                self.assertEqual(high_numbers(text), set())

    def test_no_host_port_is_written_at_or_above_the_floor(self) -> None:
        found = high_numbers_in_the_tree()
        unexplained = {
            name: numbers - NOT_A_PORT.get(name, set()) for name, numbers in found.items()
        }
        self.assertEqual({name: left for name, left in unexplained.items() if left}, {})
        stale = {
            name: numbers - found.get(name, set()) for name, numbers in NOT_A_PORT.items()
        }
        self.assertEqual(
            {name: left for name, left in stale.items() if left},
            {},
            "an entry here no longer has a number",
        )


if __name__ == "__main__":
    unittest.main()
