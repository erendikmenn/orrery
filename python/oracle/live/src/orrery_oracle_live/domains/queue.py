"""QueueMachine exercises real job leases with a contract-scripted worker."""

from typing import Any

from orrery_oracle.model.queue import JobModel

from . import worker
from .common import Context


class QueueMachine:
    name = "queue"
    spec = "data-model.md#12-postgres-schema"

    def __init__(self, context: Context):
        self.c = context
        self.job: dict[str, Any] = {}
        self.model = JobModel()
        self.leased: dict[str, Any] | None = None

    def setup(self) -> None:
        c = self.c
        c.setup(self.name, run=True)
        with worker.synchronized():
            self.job = c.request(
                "POST",
                "/api/v1/evaluators/test",
                {
                    "run_id": c.run_id,
                    "wait_seconds": 0,
                    "evaluator": {
                        "name": "scripted",
                        "kind": "code",
                        "feedback_keys": ["quality"],
                        "config": {
                            "source": (
                                "def evaluate(run, example):\n"
                                '    return {"key": "quality", "score": 1}\n'
                            )
                        },
                    },
                },
                status=202,
            )
            c.check("new job queued", "queued", self.job["status"], 11)
            self.model.max_attempts = self.job["max_attempts"]

    def step(self, action: dict[str, Any]) -> None:
        if self.model.status == "queued" and action["mode"] != "cancel":
            worker.wait_ready(self.c, self.job["id"])
        with worker.synchronized():
            self._step(action)

    def _step(self, action: dict[str, Any]) -> None:
        c, model, identity = self.c, self.model, self.job["id"]
        mode = action["mode"]
        if model.status == "queued" and (obtained := worker.pending(identity)) is not None:
            self.leased = obtained
            c.secrets.add(obtained["secret_role"])
            model.lease("oracle-script")
            c.check("broker lease increments attempt", model.attempts, obtained["attempts"], 11)
            c.hit("broker-lease")
        if model.status in ("failed", "cancelled"):
            model.transition("retry")
            c.request("POST", f"/api/v1/jobs/{identity}/retry")
            self.leased = None
            c.hit("manual-retry")
        elif model.status == "succeeded":
            c.request("POST", f"/api/v1/jobs/{identity}/cancel", status=409)
            c.hit("terminal-cancel-fenced")
        elif mode == "cancel":
            model.transition("cancel")
            c.request("POST", f"/api/v1/jobs/{identity}/cancel")
            c.hit("cancel")
        else:
            if model.status == "queued":
                self.leased = worker.lease(c, identity)
                model.lease("oracle-script")
                c.check("lease attempt increments", model.attempts, self.leased["attempts"], 11)
                c.hit("lease")
            assert self.leased is not None
            if mode == "stale":
                before = c.request("GET", f"/api/v1/jobs/{identity}")
                for operation in ("heartbeat", "complete", "fail"):
                    worker.call(
                        c,
                        self.leased,
                        operation,
                        {
                            "worker_id": "foreign-worker",
                            "result": {"feedback_ids": []},
                            "error": "scripted",
                            "retryable": False,
                        },
                        status=409,
                    )
                after = c.request("GET", f"/api/v1/jobs/{identity}")
                c.check("fenced calls preserve job", before, after, 11)
                c.hit("stale-heartbeat-complete-fail")
            elif mode == "grants":
                c.request("GET", "/api/v1/datasets", role=self.leased["secret_role"], status=403)
                c.request("GET", "/api/v1/runs/" + c.run_id, role=self.leased["secret_role"])
                c.hit("job-grant-check")
            else:
                operation = mode if mode in ("heartbeat", "complete") else "fail"
                retryable = mode == "retryable" and model.attempts <= 2
                model.transition(
                    operation, worker="oracle-script", attempt=model.attempts, retryable=retryable
                )
                worker.call(
                    c,
                    self.leased,
                    operation,
                    {
                        "result": {"feedback_ids": []},
                        "error": "scripted",
                        "retryable": retryable,
                        "retry_after_seconds": 1,
                    },
                )
                c.hit(operation)
        observed = c.request("GET", f"/api/v1/jobs/{identity}")
        c.check(
            "job lifecycle",
            {
                "status": model.status,
                "attempts": model.attempts,
                "max_attempts": model.max_attempts,
            },
            {k: observed[k] for k in ("status", "attempts", "max_attempts")},
            11,
        )
        if self.leased and model.status != "leased":
            c.request(
                "GET", "/api/v1/runs/" + c.run_id, role=self.leased["secret_role"], status=401
            )
            worker.call(c, self.leased, "heartbeat", {}, status=409)
            c.hit("ended-lease-revoked")

    def cleanup(self) -> None:
        with worker.synchronized():
            if self.job and self.model.status in ("queued", "leased"):
                self.c.request("POST", f"/api/v1/jobs/{self.job['id']}/cancel")
            if self.job:
                worker.forget(self.job["id"])

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {
                "mode": c.random.choice(
                    ["heartbeat", "stale", "fail", "retryable", "cancel", "grants", "complete"]
                )
            }
            for _ in range(steps)
        ]
