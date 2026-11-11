"""Seeded fresh-workspace runs, failure reports, replay and delta minimization."""

import argparse
import concurrent.futures
import hashlib
import json
import re
import subprocess
import time
from collections import Counter
from pathlib import Path
from typing import Any, cast

import httpx

from orrery_oracle.model.canonical import Json
from orrery_oracle.report.render_html import render as render_html
from orrery_oracle.report.trace_report import TraceReport, compare

from ..stack import ENDPOINT, PROJECT, ROOT, STATE
from .annotation import AnnotationQueueMachine
from .common import Context, Divergence
from .datasets import DatasetMachine
from .experiments import ExperimentMachine
from .feedback import FeedbackMachine
from .queue import QueueMachine
from .rules import RuleMachine
from .sdk_evaluate import SdkEvaluateMachine
from .tenancy import TenancyMachine

# IO 2.2: the entry point a write belongs to. Setup writes count too (a sequence that
# ingests the run it scores does send E3 a write); E13 counts only a rename or delete,
# since every sequence creates its project.
ENTRY_POINTS = (
    (re.compile(r"^/langsmith/runs/multipart$"), "E1"),
    (re.compile(r"^/langsmith/runs/batch$"), "E2"),
    (re.compile(r"^/langsmith/runs(/[^/]+)?$"), "E3"),
    (re.compile(r"^(/langsmith/otel)?/v1/traces$"), "E4"),
    (re.compile(r"^(/langsmith|/api/v1)/feedback"), "E5"),
    (
        re.compile(r"^(/langsmith(/v1/platform)?/(datasets|examples)|/api/v1/datasets)"),
        "E6",
    ),
    (re.compile(r"^/api/v1/(worker|jobs)"), "E8"),
    (re.compile(r"^/api/v1/(evaluators|evaluator-rules)"), "E9"),
    (re.compile(r"^/api/v1/experiments"), "E10"),
    (re.compile(r"^/api/v1/annotation-queues|^/langsmith/annotation-queues"), "E11"),
    (re.compile(r"^/api/v1/model-prices"), "E12"),
)
READ_POSTS = re.compile(r"/(query|search|compare|stats)$|/items/next$|/worker/jobs/lease$")
LIFECYCLE = re.compile(r"^(/api/v1/projects|/langsmith/sessions)/[^/]+$")


def entry_points(log: list[Any]) -> set[str]:
    """The IO 2.2 entry points a sequence's writes reached."""
    result: set[str] = set()
    for record in log:
        method, path = record["method"], record["path"].split("?")[0]
        if method in ("PATCH", "DELETE") and LIFECYCLE.match(path):
            result.add("E13")
        if method == "GET" or (method == "POST" and READ_POSTS.search(path)):
            continue
        for pattern, name in ENTRY_POINTS:
            if pattern.match(path):
                result.add(name)
                break
    return result


def writes(log: list[Any]) -> int:
    return sum(
        1
        for record in log
        if record["method"] != "GET"
        and not (record["method"] == "POST" and READ_POSTS.search(record["path"].split("?")[0]))
    )


MACHINES: dict[str, Any] = {
    "feedback": FeedbackMachine,
    "dataset": DatasetMachine,
    "queue": QueueMachine,
    "rule": RuleMachine,
    "tenancy": TenancyMachine,
    "annotation": AnnotationQueueMachine,
    "experiment": ExperimentMachine,
    "evaluate": SdkEvaluateMachine,
}


def exception_chain(exc: BaseException) -> list[dict[str, Any]]:
    """Retain types and OS error numbers, never credential-bearing exception text."""
    pending = [exc]
    seen: set[int] = set()
    result: list[dict[str, Any]] = []
    while pending and len(result) < 16:
        error = pending.pop()
        if id(error) in seen:
            continue
        seen.add(id(error))
        item: dict[str, Any] = {"type": type(error).__name__}
        if isinstance(error, OSError) and type(error.errno) is int:
            item["errno"] = error.errno
        result.append(item)
        for related in (error.__cause__, error.__context__):
            if related is not None:
                pending.append(related)
        if isinstance(error, BaseExceptionGroup):
            pending.extend(error.exceptions)
    return result


def execute(
    endpoint: str, name: str, seed: int, plan: list[dict[str, Any]]
) -> tuple[Context, str | None]:
    c = Context(endpoint, seed)
    machine = MACHINES[name](c)
    failure = None
    try:
        machine.setup()
        for action in plan:
            machine.step(action)
        if hasattr(machine, "finalize"):
            machine.finalize()
    except Divergence as exc:
        failure = re.sub(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", "<id>", str(exc))
    except Exception as exc:
        # Retain model/driver failures too, without exception text that might hold credentials.
        transport = isinstance(exc, httpx.HTTPError)
        failure = ("transport exception: " if transport else "model/driver exception: ") + type(
            exc
        ).__name__
        c.error_info = exception_chain(exc)
        c.checks.append(
            compare(
                1 if transport else 0,
                "sequence completes",
                type(exc).__name__,
                note=failure,
            )
        )
    finally:
        try:
            if hasattr(machine, "cleanup"):
                machine.cleanup()
        except Exception as exc:
            if failure is None:
                failure = "cleanup exception: " + type(exc).__name__
                c.checks.append(compare(0, "cleanup completes", type(exc).__name__, note=failure))
        finally:
            c.close()
    return c, failure


def minimize(
    endpoint: str, name: str, seed: int, plan: list[dict[str, Any]], signature: str
) -> list[dict[str, Any]]:
    candidate = list(plan)
    granularity = 2
    while candidate:
        size = max(1, (len(candidate) + granularity - 1) // granularity)
        reduced = False
        for offset in range(0, len(candidate), size):
            smaller = candidate[:offset] + candidate[offset + size :]
            _, failure = execute(endpoint, name, seed, smaller)
            if failure == signature:
                candidate = smaller
                granularity = max(2, granularity - 1)
                reduced = True
                break
        if not reduced:
            if granularity >= len(candidate):
                break
            granularity = min(len(candidate), granularity * 2)
    return candidate


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("machine", choices=list(MACHINES))
    parser.add_argument("--endpoint", default=ENDPOINT)
    parser.add_argument("--seed", type=int, default=2026102900)
    parser.add_argument("--sequences", type=int, default=100)
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--output", type=Path, default=STATE / "domains")
    parser.add_argument("--plan", type=Path)
    parser.add_argument("--minimize", action="store_true")
    parser.add_argument("--max-failures", type=int, default=10)
    args = parser.parse_args()
    if args.sequences < 1 or args.workers < 1 or args.max_failures < 1:
        parser.error("sequences, workers and max-failures must be positive")
    dirty = subprocess.run(
        ["git", "status", "--porcelain"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    if dirty:
        parser.error("campaign runs require a clean committed tree")
    binary_hash = hashlib.sha256((ROOT / "target/debug/orrery").read_bytes()).hexdigest()
    args.output.mkdir(parents=True, exist_ok=True)
    commit = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    start = time.monotonic()
    totals: Counter[str] = Counter()
    coverage: Counter[str] = Counter()
    points: Counter[str] = Counter()
    signatures: dict[str, Any] = {}
    records: list[Any] = []
    aborted = False

    def run(index: int) -> tuple[Context, str | None, list[dict[str, Any]]]:
        seed = args.seed + index
        if args.plan:
            plan = json.loads(args.plan.read_text())["actions"]
        else:
            generator = Context(args.endpoint, seed)
            plan = MACHINES[args.machine].plan(generator, args.steps)
            generator.close()
        c, failure = execute(args.endpoint, args.machine, seed, plan)
        return c, failure, plan

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        # Bound retained Context/oplog memory even when an early sequence is slow.
        window = min(args.workers * 2, args.sequences)
        indices = iter(range(window, args.sequences))
        pending = {pool.submit(run, i) for i in range(window)}
        while pending:
            finished, pending = concurrent.futures.wait(
                pending, return_when=concurrent.futures.FIRST_COMPLETED
            )
            future = finished.pop()
            pending.update(finished)
            if not aborted and (index := next(indices, None)) is not None:
                pending.add(pool.submit(run, index))
            c, failure, plan = future.result()
            totals["sequences"] += 1
            totals["requests"] += len(c.log)
            totals["writes"] += writes(c.log)
            reached = entry_points(c.log) | c.entry_points
            points.update(reached)
            totals["checks"] += len(c.checks)
            totals["failed" if failure else "known_divergence" if c.known else "passed"] += 1
            if totals["failed"] >= args.max_failures:
                aborted = True
            coverage.update(c.coverage)
            record = {
                "seed": c.seed,
                "workspace": c.workspace,
                "failure": failure,
                "known_findings": sorted(c.known),
                "exception_chain": c.error_info,
                "requests": len(c.log),
                "writes": writes(c.log),
                "entry_points": sorted(reached),
                "checks": len(c.checks),
            }
            records.append(record)
            if failure or c.known:
                directory = args.output / str(c.seed)
                directory.mkdir(exist_ok=True)
                (directory / "oplog.jsonl").write_text(
                    "".join(json.dumps(row) + "\n" for row in c.log)
                )
                (directory / "plan.json").write_text(
                    json.dumps({"seed": c.seed, "actions": plan}, indent=2) + "\n"
                )
                report = TraceReport(
                    args.machine,
                    failure or ", ".join(sorted(c.known)),
                    c.log,
                    tuple(c.checks),
                    (
                        f"python -m orrery_oracle_live.domains.runner {args.machine} "
                        f"--seed {c.seed} --sequences 1 --plan {directory / 'plan.json'}"
                    ),
                    "oplog.jsonl",
                    workspace_id=c.workspace,
                    seed=str(c.seed),
                    lane="local-w3",
                    commit=commit,
                    spec_refs=(MACHINES[args.machine].spec,),
                    policies={"exception_chain": cast(Json, c.error_info)},
                )
                (directory / "trace-report.json").write_text(
                    json.dumps(report.to_json(), indent=2) + "\n"
                )
                (directory / "trace-report.html").write_text(render_html(report))
                if failure and failure not in signatures:
                    shortest = (
                        minimize(args.endpoint, args.machine, c.seed, plan, failure)
                        if args.minimize
                        else plan
                    )
                    signatures[failure] = {
                        "seed": c.seed,
                        "classification": "untriaged",
                        "actions": shortest,
                        "minimized": args.minimize,
                    }
            if totals["sequences"] % 25 == 0:
                print(json.dumps(dict(totals)), flush=True)
            summary = {
                "machine": args.machine,
                "requested_sequences": args.sequences,
                "stopped_after_failure_limit": aborted,
                "commit": commit,
                "provenance": {
                    "clean_tree_at_start": True,
                    "binary_sha256": binary_hash,
                    "workers": args.workers,
                    "stack": PROJECT,
                },
                "seed": args.seed,
                "steps": args.steps,
                "counts": dict(totals),
                "entry_points": dict(points),
                "coverage": dict(coverage),
                "seconds": time.monotonic() - start,
                "failures": signatures,
                "sequences": records,
                "unchecked": ["archive", "SQL rows", "metrics", "replay", "logs"],
            }
            if totals["sequences"] % 25 == 0 or totals["sequences"] == args.sequences:
                (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    summary["provenance"]["clean_tree_at_end"] = not subprocess.run(
        ["git", "status", "--porcelain"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({k: v for k, v in summary.items() if k != "sequences"}), flush=True)
    if totals["failed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
