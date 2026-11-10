"""AnnotationQueueMachine: reservations, corrections, rubric checks and progress."""

import time
from typing import Any

from orrery_oracle.model.annotation import AnnotationModel
from orrery_oracle.model.ids import feedback_id

from .common import Context


class AnnotationQueueMachine:
    name = "annotation"
    spec = "langsmith-compat.md#10-annotation-queues-p1"

    def __init__(self, context: Context):
        self.c = context
        self.model = AnnotationModel()
        self.queue = ""
        self.items: list[str] = []
        self.scores: dict[str, Any] = {}
        self.targets: list[dict[str, Any]] = []

    def setup(self) -> None:
        c = self.c
        c.setup(self.name, run=True)
        c.request(
            "PUT",
            "/api/v1/feedback-configs/quality",
            {"config": {"type": "continuous", "min": 0, "max": 1}},
        )
        self.queue = c.request(
            "POST",
            "/api/v1/annotation-queues",
            {
                "name": "reviews",
                "reservation_seconds": 300,
                "rubric_items": [{"feedback_key": "quality", "is_required": True}],
            },
            status=201,
        )["id"]
        self.targets = [
            {"target_kind": "run", "run_id": c.run_id},
            {"target_kind": "thread", "project_id": c.project, "thread_id": "oracle-thread"},
        ]
        for target in self.targets:
            item = c.request(
                "POST",
                f"/api/v1/annotation-queues/{self.queue}/items",
                {"items": [target]},
                status=201,
            )["items"][0]
            self.items.append(item["id"])
            self.model.states[item["id"]] = "pending"
        c.request("DELETE", "/api/v1/feedback-configs/quality", status=409)

    def step(self, action: dict[str, Any]) -> None:
        c, model = self.c, self.model
        base = "/api/v1/annotation-queues/" + self.queue
        reviewer, mode = action["reviewer"], action["mode"]
        now = time.time()
        if mode == "reserve":
            expected = model.reserve(reviewer, now, 300)
            actual = c.request(
                "POST",
                base + "/items/next",
                {"reviewer": reviewer},
                status=200 if expected else 204,
            )
            c.check("reservation selection and renewal", expected, actual["id"] if actual else None)
            c.hit("reserve-or-renew")
        elif mode == "duplicate":
            c.request("POST", base + "/items", {"items": self.targets}, status=201)
            c.hit("duplicate-items-no-op")
        else:
            item = self.items[action["slot"] % len(self.items)]
            owner, until = model.reservations.get(item, ("", 0))
            conflict = model.states[item] != "pending" or (owner != reviewer and until > now)
            invalid = mode in ("missing", "invalid")
            status = "skipped" if mode == "skip" else "completed"
            scores = (
                []
                if mode in ("skip", "missing")
                else [{"key": "quality", "score": 2 if mode == "invalid" else action["score"]}]
            )
            expected_status = 409 if conflict else 400 if invalid else 200
            answer = c.request(
                "POST",
                f"{base}/items/{item}/submit",
                {"status": status, "reviewer": reviewer, "scores": scores},
                status=expected_status,
            )
            if expected_status == 200:
                model.submit(item, reviewer, status, now)
                if scores:
                    identity = str(feedback_id(f"annotation:{self.queue}:{item}", "quality"))
                    self.scores[identity] = action["score"]
                    c.check(
                        "annotation deterministic feedback",
                        [identity],
                        [row["id"] for row in answer["feedback"]],
                        12,
                    )
                c.hit("submit-" + status)
            else:
                c.hit("refuse-" + str(expected_status))
        actual = c.request("GET", base)
        c.check("annotation progress counts", model.counts(time.time()), actual["item_counts"])
        listed = c.request("GET", base + "/items")["items"]
        c.check("annotation item state", model.states, {row["id"]: row["status"] for row in listed})
        for identity, score in self.scores.items():
            row = c.request("GET", "/api/v1/feedback/" + identity)
            c.check(
                "review correction uses same feedback",
                {"score": score, "source_type": "app"},
                {k: row[k] for k in ("score", "source_type")},
                12,
            )
        size = c.request("GET", f"/langsmith/annotation-queues/{self.queue}/size")
        c.check("SDK pending size", model.counts(time.time())["pending"], size["size"], 7)

    def check_project_deletion(self) -> None:
        """Every item of this sequence targets its project: deleting it empties the queue."""
        c, model = self.c, self.model
        base = "/api/v1/annotation-queues/" + self.queue
        c.request("DELETE", "/api/v1/projects/" + c.project, status=204)
        model.delete_project(set(self.items))
        actual = c.request("GET", base)
        c.check("deleted project progress", model.counts(time.time()), actual["item_counts"])
        size = c.request("GET", f"/langsmith/annotation-queues/{self.queue}/size")
        c.check("deleted project SDK size", 0, size["size"], 7)
        c.hit("project-deleted-items")

    def cleanup(self) -> None:
        if self.queue:
            self.check_project_deletion()
            self.c.request("DELETE", "/api/v1/annotation-queues/" + self.queue, status=204)
            self.c.request("DELETE", "/api/v1/feedback-configs/quality", status=204)

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {
                "mode": c.random.choice(
                    ["reserve", "complete", "skip", "duplicate", "invalid", "missing"]
                ),
                "reviewer": c.random.choice(["alice", "bob"]),
                "slot": c.random.randrange(2),
                "score": c.random.choice([True, False, 0.5]),
            }
            for _ in range(steps)
        ]
