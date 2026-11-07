"""RuleMachine predicts the complete job set before inspecting job responses."""

import time
from datetime import UTC, datetime
from typing import Any
from uuid import UUID

from orrery_oracle.model.ids import feedback_id
from orrery_oracle.model.queue import JobModel
from orrery_oracle.model.rules import RuleRun, RuleTargetModel, expected_jobs

from . import worker
from .common import Context


class RuleMachine:
    name = "rule"
    spec = "data-model.md#11-datasets-examples-and-experiments"

    def __init__(self, context: Context):
        self.c = context
        self.rule = ""
        self.evaluator = ""
        self.runs: list[RuleRun] = []
        self.rate = [0.25, 0.5, 1.0][context.seed % 3]
        self.filtered = bool(context.seed % 2)
        self.definition: dict[str, Any] = {}
        self.job_ids: list[str] = []

    def setup(self) -> None:
        c = self.c
        c.setup(self.name)
        self.definition = {
            "name": "oracle-code",
            "kind": "code",
            "feedback_keys": ["quality"],
            "config": {
                "timeout_seconds": 30,
                "memory_mb": 512,
                "source": (
                    "def evaluate(run, example):\n"
                    '    return {"key": "quality", "score": run["inputs"]["input"] % 2}\n'
                ),
            },
        }
        self.evaluator = c.request("POST", "/api/v1/evaluators", self.definition, status=201)["id"]
        self.rule = c.request(
            "POST",
            "/api/v1/evaluator-rules",
            {
                "name": "oracle-rule",
                "evaluator_id": self.evaluator,
                "target_kind": "project",
                "project_id": c.project,
                "sampling_rate": self.rate,
                "grace_seconds": 0,
                "filter": {"op": "eq", "field": "run_type", "value": "llm"}
                if self.filtered
                else None,
            },
            status=201,
        )["id"]

    def step(self, action: dict[str, Any]) -> None:
        c = self.c
        run_id = str(UUID(int=(c.seed << 32) + len(self.runs) + 1))
        kind = action["kind"]
        extra: dict[str, Any] = {"run_type": kind}
        if not action["ended"]:
            extra["end_time"] = None
        if action["job_written"]:
            extra["extra"] = {"metadata": {"orrery_job_id": str(UUID(int=1))}}
        c.ingest(run_id, **extra)
        self.runs.append(
            RuleRun(
                UUID(run_id),
                ended=action["ended"],
                job_written=action["job_written"],
                matches=kind == "llm" if self.filtered else True,
            )
        )
        c.hit("run-" + ("ended" if action["ended"] else "open"))
        if action["job_written"]:
            c.hit("job-written-exclusion")

    def finalize(self) -> None:
        c = self.c
        expected = expected_jobs(
            UUID(self.rule),
            UUID(self.evaluator),
            self.runs,
            self.rate,
            explicit_filter=self.filtered,
        )
        deadline = time.monotonic() + 124
        started = time.monotonic()
        earliest = started + 2.1
        rows: list[Any] = []
        while time.monotonic() < deadline:
            rows = c.request("GET", f"/api/v1/jobs?rule_id={self.rule}&limit=100")["items"]
            actual = {row["idempotency_key"] for row in rows}
            c.check("rule never creates ineligible jobs", [], sorted(actual - expected), 11)
            if actual == expected and time.monotonic() >= earliest:
                break
            time.sleep(0.1)
        c.check(
            "rule creates exactly predicted jobs within deadline",
            sorted(expected),
            sorted(actual),
            11,
        )
        c.hit("settle-window-needed" if time.monotonic() - started > 4 else "fresh-window")
        c.check("one job per idempotency key", len(expected), len(rows), 11)
        self.job_ids = [row["id"] for row in rows]
        # Replacing the evaluator cannot mutate already queued revisions.
        replacement = {**self.definition, "description": "revision two"}
        revised = c.request("PUT", "/api/v1/evaluators/" + self.evaluator, replacement)
        c.check("evaluator revision increments", 2, revised["revision"])
        c.request(
            "POST",
            f"/api/v1/evaluator-rules/{self.rule}/backfill",
            {"start_time": "2026-01-01T00:00:00Z", "end_time": datetime.now(UTC).isoformat()},
            status=202,
        )
        for job in rows:
            leased = worker.lease(c, job["id"])
            revision = c.request(
                "GET",
                f"/api/v1/evaluators/{self.evaluator}/revisions/1",
                role=leased["secret_role"],
            )
            c.check("immutable evaluator source", self.definition["config"], revision["config"], 11)
            run_id = job["idempotency_key"].split(":")[3]
            identity = str(feedback_id(job["idempotency_key"], "quality"))
            payload = {
                "id": identity,
                "run_id": run_id,
                "key": "quality",
                "score": c.seed % 2,
                "source_type": "model",
                "extra": {"evaluator_id": self.evaluator, "revision": 1},
            }
            c.request("POST", "/api/v1/feedback", payload, status=201, role=leased["secret_role"])
            c.request("POST", "/api/v1/feedback", payload, status=201, role=leased["secret_role"])
            worker.call(c, leased, "complete", {"result": {"feedback_ids": [identity]}})
            feedback = c.request("GET", "/api/v1/feedback?run_id=" + run_id)["items"]
            c.check(
                "deterministic feedback id and value",
                [[identity, c.seed % 2]],
                [[entry["id"], entry["score"]] for entry in feedback],
                12,
            )
            c.hit("deterministic-feedback-upsert")
        # Observe the backfill completion before asserting no duplicate job appeared.
        # Backfills are chunked and depth-gated; six seconds is not a contract SLA.
        # Use a finite scenario budget independently of the fresh/settle deadline.
        deadline = time.monotonic() + 124
        while time.monotonic() < deadline:
            rule = c.request("GET", "/api/v1/evaluator-rules/" + self.rule)
            if rule.get("backfill", {}).get("status") == "done":
                break
            time.sleep(0.1)
        c.check("backfill reaches done", "done", rule.get("backfill", {}).get("status"), 11)
        after = c.request("GET", f"/api/v1/jobs?rule_id={self.rule}&limit=100")["items"]
        c.check(
            "backfill and online share idempotent jobs",
            sorted(self.job_ids),
            sorted(row["id"] for row in after),
            11,
        )
        c.hit("sampling-" + str(self.rate))
        c.hit("backfill-idempotency")

    def check_target_deletion(self) -> None:
        """A running backfill and the queued jobs end with the project; leased jobs stay."""
        c = self.c
        model = RuleTargetModel()
        uri = "/api/v1/evaluator-rules/" + self.rule
        since = {"start_time": "2026-01-01T00:00:00Z", "end_time": datetime.now(UTC).isoformat()}
        c.request("POST", uri + "/backfill", since, status=model.start_backfill())
        rows = c.request("GET", f"/api/v1/jobs?rule_id={self.rule}&limit=100")["items"]
        jobs = {row["id"]: JobModel(status=row["status"]) for row in rows}
        c.request("DELETE", "/api/v1/projects/" + c.project, status=204)
        model.delete_target()
        for job in jobs.values():
            job.fence("project_deleted")
        rule = c.request("GET", uri)
        c.check(
            "deleted target stops the rule",
            {"enabled": model.enabled, "status": model.backfill, "reason": model.stop_reason},
            {
                "enabled": rule["enabled"],
                "status": rule["backfill"]["status"],
                "reason": rule["backfill"]["stop_reason"],
            },
            11,
        )
        c.request("POST", uri + "/backfill", since, status=model.start_backfill())
        after = c.request("GET", f"/api/v1/jobs?rule_id={self.rule}&limit=100")["items"]
        c.check(
            "deleted target ends queued jobs",
            {identity: job.status for identity, job in jobs.items()},
            {row["id"]: row["status"] for row in after if row["id"] in jobs},
            11,
        )
        c.hit("target-deleted-backfill")

    def cleanup(self) -> None:
        if self.rule:
            with worker.synchronized():
                self.check_target_deletion()
                rows = self.c.request("GET", f"/api/v1/jobs?rule_id={self.rule}&limit=100")["items"]
                self.c.request("DELETE", "/api/v1/evaluator-rules/" + self.rule, status=204)
                for row in rows:
                    if row["status"] == "leased":
                        self.c.request("POST", f"/api/v1/jobs/{row['id']}/cancel")
                    worker.forget(row["id"])

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {
                "kind": c.random.choice(["chain", "llm"]),
                "ended": c.random.random() < 0.8,
                "job_written": c.random.random() < 0.2,
            }
            for _ in range(steps)
        ]
