"""FeedbackMachine: both APIs, immutable filing, configs, statistics and filters."""

from typing import Any
from uuid import UUID

from orrery_oracle.model.feedback import FeedbackModel, feedback_stats

from .common import Context, compact
from .companions import MULTIPART_PATH, sent_columns

CONFIG: dict[str, Any] = {"type": "continuous", "min": 0, "max": 1}
SOURCE_RUN = str(UUID(int=0x5A))
PAIRWISE = str(UUID(int=0x5B))
# Data-model 10's other columns, as each API's create takes them; the first sends none.
COLUMNS: dict[bool, tuple[dict[str, Any], ...]] = {
    True: (
        {},
        {"extra": {"error": True}},
        {"error": True, "extra": {"note": "İ😀"}},
        {"error": False, "extra": {"error": False}},
        {"feedback_config": CONFIG},
        {
            "feedback_source": {
                "type": "model",
                "metadata": {"__run": {"run_id": SOURCE_RUN}, "step": 1},
                "user_id": "u-1",
                "user_name": "Ünal",
            }
        },
        {"feedback_source": {"type": "api"}},
        {"comparative_experiment_id": PAIRWISE, "feedback_group_id": PAIRWISE},
    ),
    False: (
        {},
        {"extra": {"error": True}},
        {"extra": {"note": "İ😀"}},
        {"feedback_config": CONFIG},
        {"source_type": "model"},
        {"source_type": "api", "extra": {"error": False}},
    ),
}


def columns(action: dict[str, Any], langsmith: bool) -> dict[str, Any]:
    """The columns an action's create sends; an older plan without the entry sends none."""
    table = COLUMNS[langsmith]
    return table[int(action.get("columns", 0)) % len(table)]


def modelled(payload: dict[str, Any], langsmith: bool) -> dict[str, Any]:
    """The model's row of a create, with the error flag its statistics count."""
    flags = sent_columns(payload, langsmith=langsmith)
    return {**payload, "target": "run", "is_error": flags["is_error"]}


class FeedbackMachine:
    name = "feedback"
    spec = "data-model.md#10-feedback"

    def __init__(self, context: Context):
        self.c = context
        self.model = FeedbackModel()
        self.recreated: set[str] = set()

    def setup(self) -> None:
        self.c.setup(self.name, run=True)
        self.c.request("PUT", "/api/v1/feedback-configs/quality", {"config": CONFIG})
        self.model.configs["quality"] = dict(CONFIG)

    def step(self, action: dict[str, Any]) -> None:
        c, model = self.c, self.model
        mode = action["mode"]
        base = "/langsmith" if action["ls"] else "/api/v1"
        create_status, invalid = (200, 422) if action["ls"] else (201, 400)
        index = action["slot"]
        identity = str(UUID(int=(c.seed << 32) + index + 1))
        patch = {
            "score": action["score"],
            "value": action["value"],
            "comment": action["comment"],
            "correction": action.get("correction"),
        }
        sent = columns(action, action["ls"])
        if mode == "batched":
            self.batched(identity, patch, refused_first=bool(index % 2), sent=columns(action, True))
        elif (
            mode in ("create", "invalid") or identity not in model.rows or identity in model.deleted
        ):
            payload = {
                "id": identity,
                "run_id": c.run_id,
                "trace_id": c.run_id,
                "key": "quality",
                **patch,
                **sent,
            }
            if mode == "invalid":
                payload["score"] = 2
                c.request("POST", base + "/feedback", payload, status=invalid)
                c.hit("config-rejection-" + base)
            else:
                if identity in model.deleted:
                    self.recreated.add(identity)
                answer = c.request("POST", base + "/feedback", payload, status=create_status)
                model.create(
                    {**modelled(payload, action["ls"]), "project_id": c.project},
                    created_at=answer["created_at"],
                )
                c.hit("upsert-" + base)
        elif mode == "delete":
            c.request("DELETE", base + "/feedback/" + identity, status=200 if action["ls"] else 204)
            model.delete(identity)
            c.hit("delete-" + base)
        else:
            update: dict[str, Any] = {"comment": None} if mode == "clear" else patch
            c.request(
                "PATCH",
                base + "/feedback/" + identity,
                update,
                headers={"Content-Type": "application/merge-patch+json"}
                if not action["ls"]
                else None,
            )
            model.update(identity, update)
            c.hit("patch-" + base)
        self.verify()

    def batched(
        self, identity: str, patch: dict[str, Any], *, refused_first: bool, sent: dict[str, Any]
    ) -> None:
        """Compatibility 4.4: `feedback.{id}` parts, one of which its key's config refuses."""
        c, model = self.c, self.model
        payload: dict[str, Any] = {
            "id": identity,
            "run_id": c.run_id,
            "trace_id": c.run_id,
            "key": "quality",
            **patch,
            **sent,
        }
        refused = {**payload, "id": str(UUID(int=(c.seed << 32) + 99)), "score": 2}
        entries = [refused, payload] if refused_first else [payload, refused]
        c.request(
            "POST",
            MULTIPART_PATH,
            files=[
                ("feedback." + entry["id"], (None, compact(entry), "application/json"))
                for entry in entries
            ],
            status=202,
        )
        if identity in model.deleted:
            self.recreated.add(identity)
        # A 202 carries no row: a new entry's time comes from the read, and the audit
        # holds it to the request's archived receive time.
        stored = c.request("GET", "/api/v1/feedback/" + identity)
        model.create(
            {**modelled(payload, True), "project_id": c.project}, created_at=stored["created_at"]
        )
        c.hit("batched-refused-first" if refused_first else "batched-refused-last")

    def filing(self) -> dict[str, Any]:
        """Data-model 10: where the run this machine scores files its feedback."""
        return {
            "project_id": self.c.project,
            "run_id": self.c.run_id,
            "run_start_time": self.c.anchor.isoformat(),
        }

    def verify(self) -> None:
        c = self.c
        expected = self.model.live()
        for row in expected:
            for base in ("/api/v1", "/langsmith"):
                actual = c.request("GET", base + "/feedback/" + str(row["id"]))
                fields = ("id", "run_id", "key", "score", "value", "comment", "correction")
                layer = 7 if base == "/langsmith" else 6
                if str(row["id"]) in self.recreated:
                    c.known_check(
                        "F-007",
                        "recreated feedback created_at " + base,
                        row["created_at"],
                        actual["created_at"],
                        layer,
                    )
                else:
                    c.check(
                        "feedback created_at " + base,
                        row["created_at"],
                        actual["created_at"],
                        layer,
                    )
                c.check(
                    "feedback content " + base,
                    {f: row.get(f) for f in fields},
                    {f: actual.get(f) for f in fields},
                    7 if base == "/langsmith" else 6,
                )
        listed = c.request("GET", "/langsmith/feedback?run=" + c.run_id)
        c.check(
            "feedback list excludes tombstones",
            sorted(str(r["id"]) for r in expected),
            sorted(r["id"] for r in listed),
            7,
        )
        stats = c.request("GET", "/langsmith/runs/" + c.run_id)["feedback_stats"]
        c.check("feedback statistics", feedback_stats(expected), stats, 10)
        query = c.request(
            "POST",
            "/api/v1/runs/query",
            {
                "project_ids": [c.project],
                "time_range": {"from": "2026-01-01T00:00:00Z", "to": "2027-01-01T00:00:00Z"},
                "filter": {"op": "feedback", "key": "quality"},
                "limit": 100,
            },
        )
        c.check(
            "feedback filter membership",
            [c.run_id] if expected else [],
            sorted(r["id"] for r in query["items"]),
            9,
        )

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {
                "mode": c.random.choice(
                    ["create", "update", "delete", "clear", "invalid", "batched"]
                ),
                "ls": bool(c.random.getrandbits(1)),
                "slot": c.random.randrange(3),
                "score": c.random.choice([None, False, True, 0.25, 0.75]),
                "value": c.random.choice([None, "good", "İ😀", {"a": 1}, "x" * 257]),
                "comment": c.random.choice([None, "", "review"]),
                "correction": c.random.choice([None, "better", {"fixed": 1}]),
                "columns": c.random.randrange(len(COLUMNS[True])),
            }
            for _ in range(steps)
        ]
