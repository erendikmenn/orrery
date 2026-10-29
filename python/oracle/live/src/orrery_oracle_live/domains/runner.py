"""Seeded fresh-workspace runs, failure reports, replay and delta minimization."""

import argparse
import concurrent.futures
import json
import re
import subprocess
import time
from collections import Counter
from pathlib import Path
from typing import Any

from orrery_oracle.report.render_html import render as render_html
from orrery_oracle.report.trace_report import TraceReport, compare

from ..stack import ROOT, STATE
from .annotation import AnnotationQueueMachine
from .common import Context, Divergence
from .datasets import DatasetMachine
from .feedback import FeedbackMachine
from .queue import QueueMachine
from .rules import RuleMachine
from .tenancy import TenancyMachine

MACHINES: dict[str, Any] = {
    "feedback": FeedbackMachine,
    "dataset": DatasetMachine,
    "queue": QueueMachine,
    "rule": RuleMachine,
    "tenancy": TenancyMachine,
    "annotation": AnnotationQueueMachine,
}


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
        failure = "model/driver exception: " + type(exc).__name__
        c.checks.append(compare(0, "sequence completes", type(exc).__name__, note=failure))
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
    parser.add_argument("--endpoint", default="http://127.0.0.1:43484")
    parser.add_argument("--seed", type=int, default=2026102900)
    parser.add_argument("--sequences", type=int, default=100)
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--output", type=Path, default=STATE / "domains")
    parser.add_argument("--plan", type=Path)
    parser.add_argument("--minimize", action="store_true")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    commit = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()
    start = time.monotonic()
    totals: Counter[str] = Counter()
    coverage: Counter[str] = Counter()
    signatures: dict[str, Any] = {}
    records: list[Any] = []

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
        for c, failure, plan in pool.map(run, range(args.sequences)):
            totals["sequences"] += 1
            totals["requests"] += len(c.log)
            totals["checks"] += len(c.checks)
            totals["failed" if failure else "passed"] += 1
            coverage.update(c.coverage)
            record = {
                "seed": c.seed,
                "failure": failure,
                "requests": len(c.log),
                "checks": len(c.checks),
            }
            records.append(record)
            if failure:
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
                    failure,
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
                )
                (directory / "trace-report.json").write_text(
                    json.dumps(report.to_json(), indent=2) + "\n"
                )
                (directory / "trace-report.html").write_text(render_html(report))
                if failure not in signatures:
                    shortest = (
                        minimize(args.endpoint, args.machine, c.seed, plan, failure)
                        if args.minimize
                        else plan
                    )
                    signatures[failure] = {
                        "seed": c.seed,
                        "classification": "model bug" if "exception:" in failure else "untriaged",
                        "actions": shortest,
                        "minimized": args.minimize,
                    }
            if totals["sequences"] % 25 == 0:
                print(json.dumps(dict(totals)), flush=True)
            summary = {
                "machine": args.machine,
                "commit": commit,
                "seed": args.seed,
                "steps": args.steps,
                "counts": dict(totals),
                "coverage": dict(coverage),
                "seconds": time.monotonic() - start,
                "failures": signatures,
                "sequences": records,
                "unchecked": ["archive", "SQL rows", "metrics", "replay", "logs"],
            }
            (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({k: v for k, v in summary.items() if k != "sequences"}), flush=True)
    if totals["failed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
