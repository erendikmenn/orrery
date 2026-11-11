"""Parallel lockstep volume: many seeded `run` campaigns, one per owned server at a time.

Each campaign talks to exactly one server process, so the per-process metric deltas the
checker compares (C5) see only its own requests. Every run keeps its own summary, plans
and reports; this command adds them up and keeps every divergence signature with the
run that found it. Spec: campaign IO 5.2, 10.2 and 10.5.
"""

import argparse
import concurrent.futures
import hashlib
import json
import queue
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from .stack import BASE, LAST, ROOT


def clean() -> bool:
    return not subprocess.run(
        ["git", "status", "--porcelain"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoints", required=True, help="comma-separated owned servers")
    parser.add_argument("--runs", type=int, required=True)
    parser.add_argument("--sequences", type=int, default=100, help="per run")
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--seed", type=int, required=True, help="run i uses seed + i")
    parser.add_argument("--first-run", type=int, default=0)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    endpoints = args.endpoints.split(",")
    for endpoint in endpoints:
        parsed = urlsplit(endpoint)
        if parsed.hostname != "127.0.0.1" or not BASE <= (parsed.port or 0) <= LAST:
            parser.error("every endpoint must be a loopback server of this lane")
    if len(set(endpoints)) != len(endpoints):
        parser.error("an endpoint serves one campaign at a time")
    if not clean():
        parser.error("volume runs require a clean committed tree")
    args.output.mkdir(parents=True, exist_ok=True)
    commit = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()
    binary = hashlib.sha256((ROOT / "target/debug/orrery").read_bytes()).hexdigest()
    free: queue.Queue[str] = queue.Queue()
    for endpoint in endpoints:
        free.put(endpoint)
    started = time.monotonic()

    def run(index: int) -> dict[str, Any]:
        endpoint = free.get()
        try:
            directory = args.output / f"run-{index:05d}"
            seed = args.seed + index
            with (args.output / f"run-{index:05d}.log").open("wb") as log:
                code = subprocess.run(
                    [
                        sys.executable,
                        "-m",
                        "orrery_oracle_live.cli",
                        "run",
                        "--endpoint",
                        endpoint,
                        "--sequences",
                        str(args.sequences),
                        "--steps",
                        str(args.steps),
                        "--seed",
                        str(seed),
                        "--output",
                        str(directory),
                    ],
                    cwd=ROOT,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=False,
                ).returncode
            summary_path = directory / "summary.json"
            summary = json.loads(summary_path.read_text()) if summary_path.exists() else {}
            return {"index": index, "seed": seed, "endpoint": endpoint, "exit": code, **summary}
        finally:
            free.put(endpoint)

    results: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(endpoints)) as pool:
        futures = [
            pool.submit(run, index) for index in range(args.first_run, args.first_run + args.runs)
        ]
        for future in concurrent.futures.as_completed(futures):
            results.append(future.result())
            write(args, results, commit, binary, started, endpoints)
    write(args, results, commit, binary, started, endpoints, final=True)
    if any(r["exit"] != 0 or r.get("divergences") for r in results):
        raise SystemExit(1)


def write(
    args: argparse.Namespace,
    results: list[dict[str, Any]],
    commit: str,
    binary: str,
    started: float,
    endpoints: list[str],
    *,
    final: bool = False,
) -> None:
    totals: Counter[str] = Counter()
    coverage: Counter[str] = Counter()
    points: Counter[str] = Counter()
    divergences: dict[str, Any] = {}
    for result in sorted(results, key=lambda r: r["index"]):
        for key in ("started_sequences", "completed_sequences", "operations", "decoded_operations"):
            totals[key] += int(result.get(key, 0))
        totals["runs"] += 1
        totals["failed_runs"] += result["exit"] != 0
        coverage.update(result.get("coverage", {}))
        points.update(result.get("entry_points", {}))
        for signature, plan in result.get("divergences", {}).items():
            divergences.setdefault(signature, {"run": result["index"], "plan": plan})
    summary = {
        "commit": commit,
        "binary_sha256": binary,
        "clean_tree_at_start": True,
        "clean_tree_at_end": clean() if final else None,
        "seed": args.seed,
        "first_run": args.first_run,
        "runs_requested": args.runs,
        "sequences_per_run": args.sequences,
        "steps": args.steps,
        "endpoints": endpoints,
        "seconds": time.monotonic() - started,
        "totals": dict(totals),
        "entry_points": dict(points),
        "coverage": dict(coverage),
        "divergences": divergences,
        "runs": [
            {
                key: result.get(key)
                for key in (
                    "index",
                    "seed",
                    "endpoint",
                    "exit",
                    "completed_sequences",
                    "operations",
                    "decoded_operations",
                )
            }
            for result in sorted(results, key=lambda r: r["index"])
        ],
    }
    (args.output / "volume-summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
