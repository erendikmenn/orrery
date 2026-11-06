"""Named concurrency, expiration, fairness and attachment contract samples."""

import argparse
import base64
import concurrent.futures
import json
import os
import time
import traceback
from datetime import UTC, datetime
from itertools import pairwise
from pathlib import Path
from typing import Any, cast
from uuid import UUID

from orrery_oracle.model.events import timestamp_us
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import TraceReport, compare

from ..stack import STATE
from . import worker
from .annotation import AnnotationQueueMachine
from .audit import provenance
from .common import Context, Divergence, compact
from .datasets import DatasetMachine
from .queue import QueueMachine


def parallel(calls: list[Any]) -> list[Any]:
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(calls)) as pool:
        return list(pool.map(lambda call: call(), calls))


def annotation(c: Context) -> None:
    machine = AnnotationQueueMachine(c)
    machine.setup()
    base = "/api/v1/annotation-queues/" + machine.queue
    try:
        # Concurrent same-reviewer requests must renew one reservation.
        rows = parallel(
            [
                lambda: c.request("POST", base + "/items/next", {"reviewer": "alice"})
                for _ in range(4)
            ]
        )
        c.check(
            "concurrent same-reviewer reservation identity", 1, len({r["id"] for r in rows}), 12
        )
        other = c.request("POST", base + "/items/next", {"reviewer": "bob"})
        c.check(
            "different reviewers reserve different items", False, other["id"] == rows[0]["id"], 12
        )
        # Finish the two items to clear the first queue without manipulating SQL.
        for row, reviewer in ((rows[0], "alice"), (other, "bob")):
            c.request(
                "POST",
                f"{base}/items/{row['id']}/submit",
                {"reviewer": reviewer, "status": "skipped"},
            )
        expiry_queue = c.request(
            "POST",
            "/api/v1/annotation-queues",
            {"name": "expiry", "reservation_seconds": 1},
            status=201,
        )["id"]
        base = "/api/v1/annotation-queues/" + expiry_queue
        c.request(
            "POST",
            base + "/items",
            {"items": [{"target_kind": "run", "run_id": c.run_id}]},
            status=201,
        )
        first = c.request("POST", base + "/items/next", {"reviewer": "alice"})
        until = timestamp_us(first["reserved_until"]) / 1_000_000
        while time.time() <= until:
            time.sleep(min(0.1, max(0.001, until - time.time())))
        second = c.request("POST", base + "/items/next", {"reviewer": "bob"})
        c.check("expired reservation reassigned", first["id"], second["id"], 12)
        c.request(
            "POST",
            f"{base}/items/{first['id']}/submit",
            {"reviewer": "alice", "status": "completed"},
            status=409,
        )
        dataset = c.request("POST", "/api/v1/datasets", {"name": "review-copy"}, status=201)["id"]
        body = {"reviewer": "bob", "status": "completed", "add_to_dataset_id": dataset}
        c.request("POST", f"{base}/items/{first['id']}/submit", body)
        c.request("POST", f"{base}/items/{first['id']}/submit", body)
        examples = c.request("GET", f"/api/v1/datasets/{dataset}/examples")["items"]
        c.check("repeated submission copies one example", 1, len(examples), 12)
        c.check("copied run input", {"input": c.seed}, examples[0]["inputs"], 12)
        c.request("DELETE", base, status=204)
        c.hit("same-reviewer-concurrency-expiry-copy")
    finally:
        machine.cleanup()


def lease(c: Context, *, holder: str = "oracle-script", seconds: int = 60) -> dict[str, Any]:
    worker.provision()
    rows = c.request(
        "POST",
        "/api/v1/worker/jobs/lease",
        {
            "worker_id": holder,
            "kinds": ["evaluate_run"],
            "max_jobs": 1,
            "wait_seconds": 5,
            "lease_seconds": seconds,
        },
        role="ORACLE_WORKER_TOKEN",
    )["jobs"]
    c.check("eligible named-case lease", 1, len(rows), 11)
    return cast(dict[str, Any], rows[0])


def expiry(c: Context) -> None:
    machine = QueueMachine(c)
    machine.setup()
    job = lease(c, seconds=10)
    original = c.request("GET", "/api/v1/jobs/" + job["id"])
    until = timestamp_us(job["locked_until"]) / 1_000_000
    while time.time() <= until:
        time.sleep(min(0.2, max(0.001, until - time.time())))
    worker.call(c, job, "heartbeat", {}, status=409)
    c.request("GET", "/api/v1/runs/" + c.run_id, role=job["secret_role"], status=401)
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        observed = c.request("GET", "/api/v1/jobs/" + job["id"])
        if observed["status"] == "queued":
            break
        time.sleep(0.1)
    c.check("reaper requeues expired lease", "queued", observed["status"], 11)
    expired_role = "ORACLE_EXPIRED_" + job["id"].replace("-", "_")
    os.environ[expired_role] = os.environ[job["secret_role"]]
    c.secrets.add(expired_role)
    renewed = lease(c)
    c.request("GET", "/api/v1/runs/" + c.run_id, role=expired_role, status=401)
    c.check("re-lease increments attempt", job["attempts"] + 1, renewed["attempts"], 11)
    before = c.request("GET", "/api/v1/jobs/" + job["id"])
    worker.call(c, job, "complete", {"result": {"feedback_ids": []}}, status=409)
    c.check(
        "expired completion preserves new lease",
        before,
        c.request("GET", "/api/v1/jobs/" + job["id"]),
        11,
    )
    c.check(
        "first lease timestamp survives expiration",
        original["first_leased_at"],
        before["first_leased_at"],
        11,
    )
    worker.call(c, renewed, "complete", {"result": {"feedback_ids": []}})
    c.hit("expiry-heartbeat-re-lease-fencing")


def fairness(c: Context) -> None:
    owners: dict[str, str] = {}
    workspaces = []
    for _ in range(2):
        machine = QueueMachine(c)
        machine.setup()
        workspaces.append(c.workspace)
        owners[machine.job["id"]] = c.workspace
        payload = json.loads(
            base64.b64decode(
                next(
                    row["body_base64"]
                    for row in reversed(c.log)
                    if row["path"] == "/api/v1/evaluators/test"
                )
            )
        )
        for _ in range(5):
            job = c.request("POST", "/api/v1/evaluators/test", payload, status=202)
            owners[job["id"]] = c.workspace
    leased = []
    for index in range(8):
        job = lease(c, holder=f"fair-{index}")
        leased.append((job, f"fair-{index}"))
    counts = {
        workspace: sum(owners[job["id"]] == workspace for job, _ in leased)
        for workspace in workspaces
    }
    c.check(
        "both backlogs get at least 35 percent of leases",
        True,
        all(value / 8 >= 0.35 for value in counts.values()),
        11,
    )
    more = parallel(
        [lambda i=i: (lease(c, holder=f"parallel-{i}"), f"parallel-{i}") for i in range(4)]
    )
    leased.extend(more)
    c.check(
        "concurrent leases cover backlog once",
        sorted(owners),
        sorted(job["id"] for job, _ in leased),
        11,
    )
    for job, holder in leased:
        worker.call(c, job, "complete", {"worker_id": holder, "result": {"feedback_ids": []}})
    c.hit("two-workspace-fairness-concurrent-leases")


def dataset(c: Context) -> None:
    machine = DatasetMachine(c)
    machine.setup()
    base = f"/api/v1/datasets/{machine.dataset}/examples"
    identities = [str(UUID(int=(c.seed << 32) + index + 1)) for index in range(4)]
    parallel(
        [
            lambda i=i: c.request(
                "POST",
                base,
                {"examples": [{"id": identities[i], "inputs": {"index": i}}]},
                status=201,
            )
            for i in range(4)
        ]
    )
    versions = c.request("GET", f"/langsmith/datasets/{machine.dataset}/versions")
    stamps = sorted(timestamp_us(row["as_of"]) for row in versions)
    c.check("concurrent writes each commit a dataset version", 4, len(stamps), 5)
    c.check(
        "concurrent version timestamps remain distinct milliseconds",
        True,
        all(b - a >= 1000 for a, b in pairwise(stamps)),
        5,
    )
    items = c.request("GET", base)["items"]
    c.check(
        "concurrent writes preserve all examples",
        sorted(identities),
        sorted(row["id"] for row in items),
        5,
    )
    # Invalid attachment operations must fail atomically without a new revision.
    files = [
        (identities[0], (None, "{}", "application/json")),
        (
            identities[0] + ".attachments_operations",
            (None, compact({"retain": ["missing"]}), "application/json"),
        ),
    ]
    c.request(
        "PATCH",
        f"/langsmith/v1/platform/datasets/{machine.dataset}/examples",
        files=files,
        status=422,
    )
    c.check(
        "invalid attachment edit preserves versions",
        versions,
        c.request("GET", f"/langsmith/datasets/{machine.dataset}/versions"),
        5,
    )
    c.hit("concurrent-dataset-writes-attachment-atomicity")


def exhaustion(c: Context) -> None:
    machine = QueueMachine(c)
    machine.setup()
    attempts = machine.job["max_attempts"]
    for attempt in range(1, attempts + 1):
        job = lease(c)
        c.check("exhaustion attempt increments", attempt, job["attempts"], 11)
        sent = time.time()
        worker.call(
            c,
            job,
            "fail",
            {"error": "retryable scripted failure", "retryable": True, "retry_after_seconds": 1},
        )
        observed = c.request("GET", "/api/v1/jobs/" + job["id"])
        c.check(
            "retry exhaustion terminal state",
            "failed" if attempt == attempts else "queued",
            observed["status"],
            11,
        )
        c.request("GET", "/api/v1/runs/" + c.run_id, role=job["secret_role"], status=401)
        if attempt < attempts:
            c.check(
                "retry-after lower bound",
                True,
                timestamp_us(observed["run_after"]) / 1_000_000 >= sent + 1,
                11,
            )
    c.request("POST", "/api/v1/jobs/" + machine.job["id"] + "/retry")
    final = lease(c)
    c.check(
        "manual retry after exhaustion never repeats attempt", attempts + 1, final["attempts"], 11
    )
    worker.call(c, final, "complete", {"result": {"feedback_ids": []}})
    c.hit("retry-exhaustion-provider-delay-manual-retry")


def rule_controls(c: Context) -> None:
    from .rules import RuleMachine

    machine = RuleMachine(c)
    machine.rate = 1
    machine.filtered = False
    machine.setup()
    body = {
        "name": "controlled-rule",
        "evaluator_id": machine.evaluator,
        "target_kind": "project",
        "project_id": c.project,
        "sampling_rate": 1,
        "grace_seconds": 0,
        "enabled": False,
    }
    base = "/api/v1/evaluator-rules/" + machine.rule
    try:
        c.request("PUT", base, body)
        machine.step({"kind": "chain", "ended": True, "job_written": False})
        time.sleep(2.1)
        c.check(
            "disabled rule creates no jobs",
            [],
            c.request("GET", f"/api/v1/jobs?rule_id={machine.rule}")["items"],
            11,
        )
        c.request("PUT", base, {**body, "enabled": True})
        machine.step({"kind": "chain", "ended": True, "job_written": False})
        old, new = [
            f"rule:{machine.rule}:run:{run.identity}:evaluator:{machine.evaluator}"
            for run in machine.runs
        ]
        deadline = time.monotonic() + 124
        while time.monotonic() < deadline:
            rows = c.request("GET", f"/api/v1/jobs?rule_id={machine.rule}")["items"]
            actual = {row["idempotency_key"] for row in rows}
            c.check("re-enabled rule excludes pre-enable history", False, old in actual, 11)
            if actual == {new}:
                break
            time.sleep(0.2)
        c.check("re-enabled rule sees new work", [new], sorted(actual), 11)
        c.request(
            "POST",
            base + "/backfill",
            {"start_time": "2026-01-01T00:00:00Z", "end_time": datetime.now(UTC).isoformat()},
            status=202,
        )
        deadline = time.monotonic() + 124
        while time.monotonic() < deadline:
            rows = c.request("GET", f"/api/v1/jobs?rule_id={machine.rule}")["items"]
            actual = {row["idempotency_key"] for row in rows}
            if actual == {old, new}:
                break
            time.sleep(0.2)
        c.check(
            "explicit backfill reaches disabled history once",
            sorted([old, new]),
            sorted(actual),
            11,
        )
        c.check("backfill preserves online idempotency", 2, len(rows), 11)
        c.hit("rule-disable-reenable-explicit-backfill")
    finally:
        machine.cleanup()


CASES = {
    "annotation": annotation,
    "expiry": expiry,
    "fairness": fairness,
    "dataset": dataset,
    "exhaustion": exhaustion,
    "rule_controls": rule_controls,
}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=list(CASES))
    parser.add_argument("--seed", type=int, default=2026112000)
    parser.add_argument("--output", type=Path, default=STATE / "edges")
    args = parser.parse_args()
    origin = provenance()
    results = []
    for name in [args.case] if args.case else list(CASES):
        directory = args.output / name
        directory.mkdir(parents=True, exist_ok=True)
        c = Context("http://127.0.0.1:43484", args.seed)
        failure = None
        try:
            CASES[name](c)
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
            c.checks.append(compare(0, "named case completes", type(exc).__name__, note=failure))
        finally:
            c.close()
        report = TraceReport(
            name,
            failure or "named edge case",
            c.log,
            tuple(c.checks),
            f"python -m orrery_oracle_live.domains.edges --case {name} --seed {args.seed}",
            "oplog.jsonl",
            workspace_id=c.workspace,
            seed=str(args.seed),
            commit=origin["commit"],
            lane="serial-w3",
        )
        (directory / "oplog.jsonl").write_text("".join(json.dumps(row) + "\n" for row in c.log))
        (directory / "trace-report.json").write_text(json.dumps(report.to_json(), indent=2) + "\n")
        (directory / "trace-report.html").write_text(render(report))
        result = {"case": name, "failure": failure, "coverage": c.coverage}
        results.append(result)
        print(json.dumps(result), flush=True)
    origin["clean_tree_at_end"] = provenance()["clean_tree"]
    (args.output / "summary.json").write_text(
        json.dumps({"provenance": origin, "cases": results}, indent=2) + "\n"
    )
    if any(row["failure"] for row in results):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
