"""Disposable split-topology load/fault experiment with an auditable manifest."""

from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import json
import math
import os
import platform
import signal
import subprocess
import threading
import time
import uuid
from datetime import UTC, datetime
from typing import Any

from .audit import archives, audit_single
from .catalog import CATALOG, Fault, read_scenario
from .common import (
    PORT_NAMES,
    ROLES,
    ROOT,
    Stack,
    StepError,
    failure_record,
    now_us,
    request,
    write_json,
)
from .conservation import check_runs, ledger_summary
from .probes import canaries, diagnostic_markers, info_probe, sampler
from .scenarios import SCENARIOS, Context, Scenario, overlay_args


def options() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "scenario",
        choices=(
            *sorted(p.stem for p in CATALOG.glob("*.toml")),
            "proxy-cut",
            "soak",
            "U-01",
            "U-02",
            "U-05",
            "U-06",
            "B-01",
            "B-03",
        ),
    )
    parser.add_argument("--rolling-seconds", type=int, default=30)
    parser.add_argument("--rolling-rate", type=int, default=5)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--rate", type=float, default=5)
    parser.add_argument("--duration", type=int, default=45)
    parser.add_argument("--concurrency", type=int, default=32)
    parser.add_argument("--fault-after", type=float, default=5)
    parser.add_argument("--fault-seconds", type=float, default=20)
    parser.add_argument(
        "--fault-store", choices=("clickhouse", "postgres", "s3"), default="clickhouse"
    )
    parser.add_argument("--sample-every", type=float, default=5)
    parser.add_argument("--canary-every", type=float, default=5)
    parser.add_argument("--recovery-timeout", type=float, default=60)
    args = parser.parse_args()
    args.catalog = read_scenario(args.scenario) if args.scenario.startswith("C-") else None
    if args.catalog:
        if args.catalog["blocked_reason"]:
            parser.exit(2, "blocked: " + args.catalog["blocked_reason"] + "\n")
        spec = args.catalog
        args.rate = spec["load"]["rate"]
        args.concurrency = spec["load"]["concurrency"]
        args.fault_after = spec["schedule"]["after_s"]
        args.fault_seconds = spec["schedule"]["fault_s"]
        args.duration = args.fault_after + args.fault_seconds + spec["schedule"]["recovery_load_s"]
        args.recovery_timeout = spec["recovery_deadline_s"]
    args.do_fault = bool(args.catalog) or args.scenario == "proxy-cut"
    if args.scenario.startswith(("U-", "B-")):
        args.duration = 5
    if not (
        30 <= args.rolling_seconds <= 1800
        and 1 <= args.rolling_rate <= 5
        and 0 <= args.seed < 2**64
        and 0 < args.rate <= 1000
        and 1 <= args.concurrency <= 256
        and args.duration >= 1
        and args.duration * args.rate <= 100000
        and args.fault_after >= 0
        and 0 < args.fault_seconds <= 300
        and args.sample_every >= 1
        and args.canary_every >= 1
        and 1 <= args.recovery_timeout <= 300
    ):
        parser.error("parameters exceed bounded campaign limits")
    if args.do_fault and args.duration <= args.fault_after + args.fault_seconds + 5:
        parser.error("load must continue at least five seconds beyond the fault")
    return args


def environment(run_id: str) -> dict[str, str]:
    env = {
        key: os.environ[key]
        for key in ("PATH", "HOME", "TMPDIR", "DOCKER_HOST", "DOCKER_CONTEXT")
        if key in os.environ
    }
    for key in (*PORT_NAMES, "COMPOSE_PROJECT_NAME"):
        env[key] = os.environ[key]
    env.update(
        {
            "CARGO_INCREMENTAL": "0",
            "CARGO_PROFILE_DEV_DEBUG": "0",
            "ORRERY_TEST_DATABASE": "orrery_it_" + uuid.uuid4().hex,
            "ORRERY_TEST_IMAGE": f"orrery-campaign-backend:{run_id}",
            "ORRERY_FAULTPROXY_IMAGE": f"orrery-campaign-proxy:{run_id}",
            "ORRERY_URL_SIGNING_KEY": base64.b64encode(os.urandom(32)).decode(),
            "AWS_ACCESS_KEY_ID": "orrery",
            "AWS_SECRET_ACCESS_KEY": "orrery-dev-secret",
        }
    )
    return env


def wait_ready(ports: dict[str, int], timeout: float) -> float:
    started = time.monotonic()
    while time.monotonic() - started < timeout:
        try:
            if all(
                request(ports[name], "/readyz", timeout=3)[0] == 200
                for name in (
                    "ORRERY_HTTP_PORT",
                    "ORRERY_INGEST_PORT",
                    "ORRERY_WORKER_PORT",
                )
            ):
                return time.monotonic() - started
        except Exception:
            pass
        time.sleep(0.25)
    raise StepError("wait-ready", None, f"readiness deadline of {timeout:g} s exceeded")


# The campaign host runs at most this many orrery* compose projects at once,
# every lane's included (campaign rules; the user's own trial stack counts too).
MAX_ORRERY_STACKS = 3


def wait_for_stack_slot(stack: Stack, timeout: float = 3600) -> float:
    """Waits until starting this project keeps the host within MAX_ORRERY_STACKS."""
    started = time.monotonic()
    while True:
        listed = stack.command(
            ["docker", "ps", "--format", '{{.Label "com.docker.compose.project"}}']
        )
        others = {name for name in listed.split() if name.startswith("orrery")} - {stack.project}
        if len(others) < MAX_ORRERY_STACKS:
            return time.monotonic() - started
        if time.monotonic() - started > timeout:
            raise StepError("stack-slot", None, "no free orrery stack slot within the bound")
        time.sleep(10)


def wait_ports_released(stack: Stack, timeout: float = 30) -> None:
    """OrbStack can release published ports after containers disappear."""
    deadline = time.monotonic() + timeout
    while True:
        try:
            stack.command(["python3", "scripts/lib/campaign_guard.py", "--released"])
            return
        except RuntimeError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.5)


def record_cleanup_failure(manifest: dict[str, Any], error: BaseException) -> None:
    """A verdict the run reached survives, but cannot stand beside a dirty teardown."""
    manifest["cleanup"] = "failed"
    manifest["cleanup_error"] = failure_record("cleanup", error)
    if "error" not in manifest:
        manifest["error"] = manifest["cleanup_error"]
        manifest["result_before_cleanup"] = manifest["result"]
    manifest["result"] = "infrastructure_error"


def source_fingerprint(stack: Stack) -> str:
    names = stack.command(["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"])
    digest = hashlib.sha256()
    for name in sorted(set(names.split("\0")) - {""}):
        path = ROOT / name
        if path.is_file() and not path.is_symlink():
            digest.update(name.encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def experiment(args: argparse.Namespace) -> int:
    run_id = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ") + "-" + uuid.uuid4().hex[:8]
    output = ROOT / "target" / "robustness" / run_id
    output.mkdir(parents=True)
    (output / "metrics").mkdir()
    stack = Stack(environment(run_id))
    stack.env["ORRERY_ROLLING_SECONDS"] = str(args.rolling_seconds)
    stack.env["ORRERY_ROLLING_RATE"] = str(args.rolling_rate)
    ports = {name: int(stack.env[name]) for name in PORT_NAMES}
    manifest: dict[str, Any] = {
        "schema_version": 1,
        "run_id": run_id,
        "scenario": args.scenario,
        "seed": args.seed,
        "project": stack.project,
        "ports": ports,
        "parameters": vars(args),
        "started_at_us": now_us(),
        "ledger": "ledger.jsonl",
        "samples": "samples.jsonl",
        "canaries": "canaries.jsonl",
        "findings": [],
        "result": "incomplete",
        "timings": {},
        "repro": [
            "scripts/robustness.sh",
            args.scenario,
            *[
                item
                for name, value in vars(args).items()
                if name not in ("scenario", "catalog", "do_fault")
                for item in ("--" + name.replace("_", "-"), str(value))
            ],
        ],
    }
    print(f"robustness: {output.relative_to(ROOT)}", flush=True)
    stopped = threading.Event()
    probe_failed = threading.Event()
    threads: list[threading.Thread] = []
    load: subprocess.Popen[str] | None = None
    fault: Fault | Scenario | None = None
    scenario: Scenario | None = None
    context = Context(stack, ports, output, args.seed, run_id)
    if args.catalog and args.catalog["fault"]["action"] in SCENARIOS:
        scenario = SCENARIOS[args.catalog["fault"]["action"]](context, args.catalog["fault"])
        stack.env.update(scenario.environment())
        stack.compose.extend(overlay_args(scenario))
    owns_project = False
    phase = "preflight"

    def progress(name: str) -> None:
        nonlocal phase
        phase = name
        manifest["phase"] = name
        manifest.setdefault("phase_started_at_us", {})[name] = now_us()
        write_json(output / "manifest.json", manifest)
        print(f"robustness: {name}", flush=True)

    def abort(_signum: int, _frame: object) -> None:
        raise KeyboardInterrupt

    previous = {sig: signal.signal(sig, abort) for sig in (signal.SIGTERM, signal.SIGINT)}
    try:
        stack.command(["bash", "scripts/lib/campaign-guard.sh"])
        stack.assert_empty()
        manifest["git_sha"] = stack.command(["git", "rev-parse", "HEAD"]).strip()
        manifest["source_sha256"] = source_fingerprint(stack)
        manifest["dirty_paths"] = stack.command(["git", "status", "--porcelain"]).splitlines()
        manifest["versions"] = {
            "python": platform.python_version(),
            "rustc": stack.command(["rustc", "--version"]).strip(),
            "docker": stack.command(
                ["docker", "version", "--format", "{{.Server.Version}}"]
            ).strip(),
            "compose": stack.command(["docker", "compose", "version", "--short"]).strip(),
        }
        progress("build")
        features = scenario.image_features if scenario else ""
        manifest["image_features"] = features
        for dockerfile, name in (
            ("orrery", "ORRERY_TEST_IMAGE"),
            ("faultproxy", "ORRERY_FAULTPROXY_IMAGE"),
        ):
            stack.command(
                [
                    "docker",
                    "build",
                    *(
                        ["--build-arg", f"ORRERY_FEATURES={features}"]
                        if features and dockerfile == "orrery"
                        else []
                    ),
                    "-f",
                    f"deploy/test/{dockerfile}.Dockerfile",
                    "-t",
                    stack.env[name],
                    ".",
                ],
                timeout=1800,
            )
        stack.command(
            [
                "cargo",
                "build",
                "--manifest-path",
                "harness/Cargo.toml",
                "--locked",
                "-p",
                "orrery-loadgen",
                "--target-dir",
                "target",
            ],
            timeout=600,
        )
        stack.command(
            [
                "cargo",
                "build",
                "--locked",
                "-p",
                "orrery-core",
                "--example",
                "mergecheck",
                "--target-dir",
                "target",
            ],
            timeout=600,
        )
        manifest["loadgen_sha256"] = hashlib.sha256(
            (ROOT / "target/debug/orrery-loadgen").read_bytes()
        ).hexdigest()
        stack.env["ORRERY_CURRENT_IMAGE"] = stack.env["ORRERY_TEST_IMAGE"]
        if args.scenario in ("U-01", "U-02"):
            stack.env["ORRERY_TEST_IMAGE"] = "orrery-campaign-backend:82c9724"
        progress("wait-for-stack-slot")
        manifest["timings"]["stack_slot_wait_seconds"] = wait_for_stack_slot(stack)
        progress("start-stores")
        owns_project = True
        stack.call("up", "-d", "--wait", "clickhouse", "postgres", "s3")
        stack.call("up", "-d", "clickhouse-proxy", "postgres-proxy", "s3-proxy")
        for service in ("clickhouse-proxy", "postgres-proxy", "s3-proxy"):
            for attempt in range(30):
                try:
                    stack.fault(service, {})
                    break
                except RuntimeError:
                    if attempt == 29:
                        raise
                    time.sleep(0.2)
        progress("migrate-and-bootstrap")
        stack.call("run", "--rm", "--no-deps", "api", "migrate")
        organization = json.loads(
            stack.call(
                "run", "--rm", "--no-deps", "api", "admin", "create-organization", "--name", run_id
            )
        )["id"]
        workspace = json.loads(
            stack.call(
                "run",
                "--rm",
                "--no-deps",
                "api",
                "admin",
                "create-workspace",
                "--organization",
                organization,
                "--name",
                run_id,
            )
        )["id"]
        os.environ["ORRERY_API_KEY"] = json.loads(
            stack.call(
                "run",
                "--rm",
                "--no-deps",
                "api",
                "admin",
                "create-api-key",
                "--workspace",
                workspace,
                "--name",
                "campaign",
            )
        )["key"]
        stack.env["ORRERY_API_KEY"] = os.environ["ORRERY_API_KEY"]
        # Only fake local S3 credentials reach the inventory prober.
        for name in ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
            os.environ[name] = stack.env[name]
        manifest["workspace"] = workspace
        context.workspace = workspace
        stack.env["ORRERY_WORKSPACE"] = workspace
        stack.call("up", "-d", *ROLES, *(scenario.services if scenario else ()))
        wait_ready(ports, 90)
        if scenario:
            progress("scenario-prepare")
            scenario.prepare()
        manifest["containers"] = {
            service: json.loads(
                stack.command(
                    [
                        "docker",
                        "inspect",
                        "--format",
                        '{"id":{{json .Id}},"image":{{json .Image}}}',
                        stack.container(service),
                    ]
                )
            )
            for service in (
                *ROLES,
                "clickhouse",
                "postgres",
                "s3",
                "clickhouse-proxy",
                "postgres-proxy",
                "s3-proxy",
            )
        }
        progress("load-and-sample")
        for target, parameters in (
            (sampler, (stack, ports, output, stopped, args.sample_every, probe_failed)),
            (info_probe, (context.client_ports, output, stopped, 1, probe_failed)),
            (
                canaries,
                (
                    context.client_ports,
                    run_id,
                    output,
                    stopped,
                    args.canary_every,
                    probe_failed,
                    context.writes_paused,
                ),
            ),
        ):
            thread = threading.Thread(target=target, args=parameters, daemon=True)
            threads.append(thread)
            thread.start()
        load = subprocess.Popen(
            [
                str(ROOT / "target/debug/orrery-loadgen"),
                "--endpoint",
                f"http://127.0.0.1:{context.client_ports['ORRERY_INGEST_PORT']}",
                "--kind",
                "single",
                "--seed",
                str(args.seed),
                "--requests",
                str(math.ceil(args.rate * args.duration)),
                "--rate",
                str(args.rate),
                "--concurrency",
                str(args.concurrency),
                "--timeout-ms",
                "45000",
                "--project",
                "default",
                "--ledger",
                str(output / "ledger.jsonl"),
            ],
            cwd=ROOT,
            env=stack.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        context.load = load
        started = time.monotonic()
        manifest["timings"]["load_started_at_us"] = now_us()
        while args.do_fault and time.monotonic() - started < args.fault_after:
            time.sleep(0.1)
        if (args.do_fault and load.poll() is not None) or probe_failed.is_set():
            raise StepError("load", load.poll(), "load or sampler ended before the fault")
        fault_start = 0
        fault_end = 0
        if args.do_fault:
            progress("fault")
            fault_start = now_us()
            if args.catalog:
                fault = scenario or Fault(stack, args.catalog["fault"])
                fault.apply()
            else:
                stack.fault(args.fault_store + "-proxy", {"mode": "cut"})
            manifest["timings"]["fault_action_seconds"] = (now_us() - fault_start) / 1e6
            manifest["timings"]["fault_applied_at_us"] = fault_start
            write_json(output / "manifest.json", manifest)
            fault_clock = time.monotonic()
            while time.monotonic() - fault_clock < args.fault_seconds:
                if fault:
                    fault.tick(time.monotonic() - fault_clock)
                if probe_failed.wait(min(0.25, args.fault_seconds)):
                    raise StepError("sampler", None, "sampler failed during fault")
            if fault:
                fault.restore()
            else:
                stack.fault(args.fault_store + "-proxy", {})
            fault_end = now_us()
            manifest["timings"]["fault_released_at_us"] = fault_end
            manifest["timings"]["fault_duration_seconds"] = (fault_end - fault_start) / 1e6
        progress("recovery")
        manifest["timings"]["readiness_recovery_seconds"] = wait_ready(ports, args.recovery_timeout)
        while load.poll() is None or time.monotonic() - started < args.duration:
            if probe_failed.is_set() or time.monotonic() - started > args.duration + 90:
                raise StepError("load", None, "load deadline, probe or disk floor failed")
            time.sleep(0.2)
        load_stdout, _ = load.communicate()
        if load.returncode:
            raise StepError("load", load.returncode, "load generator failed")
        manifest["load_summary"] = json.loads(load_stdout)
        stopped.set()
        for thread in threads:
            thread.join(50)
        if any(thread.is_alive() for thread in threads) or probe_failed.is_set():
            raise StepError("sampler", None, "probe lifecycle or disk floor failed")
        progress("conservation")
        summary = ledger_summary(
            output / "ledger.jsonl",
            fault_start,
            fault_end,
            transport_errors_allowed=bool(
                args.catalog and args.catalog["transport_errors_allowed"]
            ),
        )
        manifest["ledger_summary"] = summary
        manifest["conservation"] = check_runs(
            summary["acknowledged_runs"], ports["ORRERY_HTTP_PORT"], args.recovery_timeout
        )
        if summary["requests"] != math.ceil(args.rate * args.duration):
            raise StepError("conservation", None, "ledger count differs from scheduled load")
        canary_rows = [
            json.loads(line) for line in (output / "canaries.jsonl").read_text().splitlines()
        ]
        info_rows = [json.loads(line) for line in (output / "info.jsonl").read_text().splitlines()]
        manifest["info_probe"] = {
            "attempts": len(info_rows),
            "violations": [
                row
                for row in info_rows
                if row["status"] != 200
                and not (
                    row["status"] is None
                    and args.catalog
                    and args.catalog["transport_errors_allowed"]
                    and fault_start <= row["at_us"] <= fault_end + args.recovery_timeout * 1e6
                )
            ],
        }
        if not info_rows or manifest["info_probe"]["violations"]:
            manifest["findings"].append("info_capability_route_contract")
        manifest["canary_summary"] = {
            "attempts": len(canary_rows),
            "failures": sum(
                not row["contract_ok"] or row.get("readback_ok") is False for row in canary_rows
            ),
        }
        manifest["canary_summary"]["ingest_contract_failures"] = sum(
            not row["contract_ok"]
            and not (
                args.catalog
                and args.catalog["transport_errors_allowed"]
                and row["write_status"] is None
            )
            for row in canary_rows
        )
        manifest["canary_summary"]["immediate_readback_failures"] = sum(
            row.get("readback_ok") is False for row in canary_rows
        )
        manifest["canary_conservation"] = check_runs(
            [row["run"] for row in canary_rows if row["write_status"] == 202],
            ports["ORRERY_HTTP_PORT"],
            args.recovery_timeout,
        )
        samples = [json.loads(line) for line in (output / "samples.jsonl").read_text().splitlines()]
        manifest["telemetry_summary"] = {
            name: sum(name in row and name not in row["errors"] for row in samples)
            for name in (*ROLES, "clickhouse", "postgres", "blobs")
        }
        optional = set(scenario.optional_telemetry) if scenario else set()
        if not all(
            count for name, count in manifest["telemetry_summary"].items() if name not in optional
        ):
            raise StepError("sampler", None, "a required telemetry source never succeeded")
        recovered_canaries = [
            row for row in canary_rows if row["at_us"] >= fault_end and row.get("readback_ok")
        ]
        manifest["timings"]["first_post_fault_canary_seconds"] = (
            (recovered_canaries[0]["completed_at_us"] - fault_end) / 1e6
            if fault_end and recovered_canaries
            else None
        )
        progress("archive-audit")
        live_snapshot: dict[str, Any] = {}
        manifest["audit"] = audit_single(
            output / "ledger.jsonl",
            scenario.read_archives()
            if scenario and scenario.file_blobs
            else archives(ports["ORRERY_S3_PORT"], workspace),
            ports["ORRERY_HTTP_PORT"],
            snapshots=live_snapshot,
            skew_us=context.clock_skew_us,
        )
        if manifest["audit"]["violations"]:
            manifest["findings"].append("ledger_read_archive_divergence")
        if manifest["audit"]["third_opinion"]["split_count"]:
            manifest["findings"].append("model_rust_live_merge_split")
        if scenario:
            progress("scenario-verify")
            scenario.verify()
            manifest["scenario_checks"] = {
                "report": scenario.report,
                "findings": scenario.findings,
            }
            manifest["findings"].extend("scenario:" + name for name in scenario.findings)
        recovery = manifest["timings"]["first_post_fault_canary_seconds"]
        if fault_end and (recovery is None or recovery > args.recovery_timeout):
            manifest["findings"].append("recovery_deadline_exceeded")
        if summary["contract_violations"]:
            manifest["findings"].append("ingest_status_contract")
        if manifest["conservation"]["unattempted_runs"]:
            manifest.setdefault("measurement_warnings", []).append("conservation_sweep_incomplete")
        if manifest["conservation"]["lost_acknowledged_runs"]:
            manifest["findings"].append("acknowledged_runs_not_readable_by_deadline")
        if manifest["canary_summary"]["ingest_contract_failures"]:
            manifest["findings"].append("canary_ingest_status_contract")
        # A read during a store outage may fail; final conservation is the durability gate.
        if manifest["canary_conservation"]["unattempted_runs"]:
            manifest["findings"].append("canary_conservation_incomplete")
        if manifest["canary_conservation"]["lost_acknowledged_runs"]:
            manifest["findings"].append("acknowledged_canaries_not_readable_by_deadline")
        if args.catalog or args.scenario.startswith(("U-", "B-")):
            from .drills import run_drill

            progress("upgrade-restore")
            manifest["drill"] = run_drill(
                "B-03" if args.catalog else args.scenario,
                stack,
                ports,
                output,
                summary["acknowledged_runs"],
                before=live_snapshot if not manifest["audit"]["violations"] else None,
            )
            for key in ("rolling_load", "new_load"):
                load_result = manifest["drill"].get(key)
                if load_result and (
                    load_result["http_successes"] != load_result["requests"]
                    or load_result["transport_errors"]
                ):
                    manifest["findings"].append(key + "_request_failures")
            if manifest["drill"].get("new_audit", {}).get("violations"):
                manifest["findings"].append("new_generation_archive_audit")
            if manifest["drill"].get("combined_replay", {}).get("digest_equal") is False:
                manifest["findings"].append("combined_generation_replay_digest_mismatch")
            if manifest["drill"].get("rolling_audit", {}).get("violations"):
                manifest["findings"].append("rolling_ledger_read_archive_divergence")
            if args.scenario == "U-06" and not manifest["drill"]["old_migration_refused"]:
                manifest["findings"].append("old_migration_did_not_refuse_new_schema")
            if any(
                manifest["drill"].get(key) is False
                for key in ("metadata_digest_equal", "events_digest_equal")
            ):
                manifest["findings"].append("restored_store_row_digest_mismatch")
            if not manifest["drill"]["digest_equal"]:
                manifest["findings"].append("upgrade_restore_digest_mismatch")
        manifest["result"] = "finding" if manifest["findings"] else "passed"
    except (Exception, KeyboardInterrupt) as error:
        manifest["result"] = "infrastructure_error"
        manifest["error"] = failure_record(phase, error)
    finally:
        for sig in previous:
            signal.signal(sig, signal.SIG_IGN)
        stopped.set()
        if load is not None and load.poll() is None:
            load.send_signal(signal.SIGINT)
            try:
                load.communicate(timeout=50)
            except subprocess.TimeoutExpired:
                load.kill()
                load.communicate()
        if fault:
            with contextlib.suppress(Exception):
                fault.restore()
        if scenario:
            with contextlib.suppress(Exception):
                scenario.cleanup()
        for thread in threads:
            thread.join(50)
        manifest["cleanup"] = "not-started"
        if owns_project and manifest["findings"]:
            try:
                diagnostic = subprocess.run(
                    ["docker", "logs", stack.container("ingest")],
                    cwd=ROOT,
                    env=stack.env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                if diagnostic.returncode == 0:
                    manifest["diagnostic_markers"] = diagnostic_markers(
                        diagnostic.stdout + diagnostic.stderr
                    )
            except Exception:
                manifest["diagnostic_markers_unavailable"] = True
        if owns_project:
            try:
                stack.call("down", "--volumes", "--remove-orphans")
                stack.assert_empty()
                wait_ports_released(stack)
                manifest["cleanup"] = "complete"
            except Exception as error:
                record_cleanup_failure(manifest, error)
        os.environ.pop("ORRERY_API_KEY", None)
        manifest["slow_steps"] = stack.slow_steps
        manifest["finished_at_us"] = now_us()
        write_json(output / "manifest.json", manifest)
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    print(f"robustness: {manifest['result']}; cleanup={manifest['cleanup']}", flush=True)
    return 0 if manifest["result"] == "passed" else 1


def main() -> int:
    return experiment(options())
