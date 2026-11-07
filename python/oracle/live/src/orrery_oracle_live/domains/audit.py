"""Serial internal-layer samples, with immutable run provenance and trace reports."""

import argparse
import hashlib
import json
import subprocess
import traceback
from pathlib import Path
from typing import Any

from orrery_oracle.model.canonical import dumps as canonical_dumps
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import TraceReport, compare

from ..probes import Probes
from ..stack import ENDPOINT, PROJECT, ROOT, STATE, environment
from .common import Context, Divergence
from .companions import compare_rows
from .internal import feedback_archive, feedback_rows, metadata, metric_delta, metrics
from .runner import MACHINES


def provenance() -> dict[str, Any]:
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()
    if dirty:
        raise RuntimeError("audit requires a clean committed tree")
    return {
        "commit": subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, check=True, capture_output=True, text=True
        ).stdout.strip(),
        "clean_tree": True,
        "binary_sha256": hashlib.sha256((ROOT / "target/debug/orrery").read_bytes()).hexdigest(),
        "stack": PROJECT,
    }


def replay_sample(c: Context, probes: Probes, directory: Path) -> None:
    before = feedback_rows(c, probes)
    segments = {
        str(p): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in (STATE / "blobs/archive/v1" / c.workspace).rglob("*.seg.zst")
    }
    result = subprocess.run(
        [
            str(ROOT / "target/debug/orrery"),
            "replay",
            "--workspace",
            c.workspace,
            "--allow-existing",
        ],
        cwd=ROOT,
        env=environment(),
        capture_output=True,
        timeout=60,
        check=False,
    )
    # This isolated replay has no credential inputs or external provider calls.
    (directory / ("replay-" + c.workspace + ".log")).write_bytes(result.stdout + result.stderr)
    c.check("sample replay exits successfully", 0, result.returncode, 14)
    after = feedback_rows(c, probes)
    c.check("replay preserves every selected feedback storage column", before, after, 14)
    c.check(
        "replay never archives itself",
        segments,
        {
            str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in (STATE / "blobs/archive/v1" / c.workspace).rglob("*.seg.zst")
        },
        14,
    )
    c.hit("allow-existing-feedback-replay")


def sample(name: str, seed: int, output: Path, origin: dict[str, Any]) -> dict[str, Any]:
    directory = output / f"{name}-{seed}"
    directory.mkdir(parents=True, exist_ok=True)
    c = Context(ENDPOINT, seed)
    machine = MACHINES[name](c)
    probes = Probes(STATE / "blobs")
    failure = None
    plan = machine.plan(c, 12)
    try:
        before = metrics(c)
        machine.setup()
        for action in plan:
            machine.step(action)
        if hasattr(machine, "finalize"):
            machine.finalize()
        metadata(c, probes, machine)
        workspaces = (
            [t["workspace"] for t in machine.tenants] if name == "tenancy" else [c.workspace]
        )
        archive_count = 0
        for workspace in workspaces:
            c.workspace = workspace
            if name == "feedback":
                configs = machine.model.configs
                compare_rows(
                    c, probes, feedback_archive(c, probes, configs), machine.filing(), configs
                )
            elif name in ("tenancy", "rule", "annotation"):
                feedback_archive(c, probes)
            archive_count += len(probes.archives(workspace))
        after = metrics(c)
        metric_delta(c, before, after, "orrery_archive_group_records_sum", archive_count)
        if name in ("queue", "rule"):
            leased = sum(
                len(row["response"]["jobs"])
                for row in c.log
                if row["path"] == "/api/v1/worker/jobs/lease"
            )
            metric_delta(c, before, after, "orrery_queue_leased_jobs_total", leased)
        for workspace in workspaces:
            c.workspace = workspace
            if probes.archives(workspace):
                replay_sample(c, probes, directory)
    except Divergence as exc:
        failure = str(exc)
    except Exception as exc:
        failure = "model/driver exception: " + type(exc).__name__
        (directory / "driver-stack.json").write_text(
            json.dumps(
                [
                    {"file": frame.filename, "line": frame.lineno, "function": frame.name}
                    for frame in traceback.extract_tb(exc.__traceback__)
                ],
                indent=2,
            )
            + "\n"
        )
        c.checks.append(compare(0, "audit completes", type(exc).__name__, note=failure))
    finally:
        try:
            if hasattr(machine, "cleanup"):
                machine.cleanup()
        except Exception as exc:
            failure = failure or "cleanup exception: " + type(exc).__name__
        probes.close()
        c.close()
    (directory / "oplog.jsonl").write_text("".join(json.dumps(row) + "\n" for row in c.log))
    (directory / "plan.json").write_text(
        json.dumps({"seed": seed, "actions": plan}, indent=2) + "\n"
    )
    report = TraceReport(
        name,
        failure or "internal-layer sample",
        c.log,
        tuple(c.checks),
        f"python -m orrery_oracle_live.domains.audit --machine {name} --seed {seed}",
        "oplog.jsonl",
        workspace_id=c.workspace,
        seed=str(seed),
        lane="serial-w3",
        commit=origin["commit"],
        spec_refs=(machine.spec, "data-model.md#84-raw-event-archive"),
    )
    (directory / "trace-report.json").write_text(canonical_dumps(report.to_json()) + "\n")
    (directory / "trace-report.html").write_text(render(report))
    return {
        "machine": name,
        "seed": seed,
        "failure": failure,
        "known_findings": sorted(c.known),
        "coverage": c.coverage,
        "requests": len(c.log),
        "checks": len(c.checks),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--machine", choices=list(MACHINES))
    parser.add_argument("--seed", type=int, default=2026111000)
    parser.add_argument("--samples", type=int, default=1)
    parser.add_argument("--output", type=Path, default=STATE / "internal-audit")
    args = parser.parse_args()
    origin = provenance()
    probes = Probes(STATE / "blobs")
    try:
        probes.validate_schema()
    finally:
        probes.close()
    results = []
    for name in [args.machine] if args.machine else list(MACHINES):
        for offset in range(args.samples):
            result = sample(name, args.seed + offset, args.output, origin)
            results.append(result)
            print(json.dumps(result), flush=True)
    origin["clean_tree_at_end"] = provenance()["clean_tree"]
    (args.output / "summary.json").write_text(
        json.dumps({"provenance": origin, "samples": results}, indent=2) + "\n"
    )
    if any(row["failure"] for row in results):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
