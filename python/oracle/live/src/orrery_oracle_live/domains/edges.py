"""Named concurrency, expiration, fairness and attachment contract samples."""

import argparse
import base64
import concurrent.futures
import json
import os
import time
import traceback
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


CASES = {"annotation": annotation, "expiry": expiry, "fairness": fairness, "dataset": dataset}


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
