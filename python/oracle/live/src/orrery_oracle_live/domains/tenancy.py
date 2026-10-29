"""TenancyMachine checks authenticated workspace reads and reused client ids."""

from typing import Any
from uuid import UUID

from orrery_oracle.model.tenancy import header_status

from .common import Context, compact


class TenancyMachine:
    name = "tenancy"
    spec = "data-model.md#2-tenancy-keys"

    def __init__(self, context: Context):
        self.c = context
        self.tenants: list[dict[str, Any]] = []

    def setup(self) -> None:
        c = self.c
        for index in range(3 + c.seed % 3):
            c.workspace = ""
            c.setup(self.name)
            canary = f"canary-{c.seed}-{index}"
            key = c.request("POST", "/api/v1/api-keys", {"name": "oracle"}, status=201)
            dataset = c.request("POST", "/api/v1/datasets", {"name": canary}, status=201)["id"]
            queue = c.request("POST", "/api/v1/annotation-queues", {"name": canary}, status=201)[
                "id"
            ]
            c.ingest(c.run_id, name=canary)
            feedback = str(UUID(int=c.seed))
            c.request(
                "POST",
                "/api/v1/feedback",
                {"id": feedback, "key": "canary", "run_id": c.run_id, "value": canary},
                status=201,
            )
            example = str(UUID(int=c.seed + 1))
            c.request(
                "POST",
                f"/api/v1/datasets/{dataset}/examples",
                {"examples": [{"id": example, "inputs": {"canary": canary}}]},
                status=201,
            )
            self.tenants.append(
                {
                    "workspace": c.workspace,
                    "project": c.project,
                    "role": key["secret_role"],
                    "dataset": dataset,
                    "queue": queue,
                    "canary": canary,
                    "feedback": feedback,
                    "example": example,
                    "key_id": key["id"],
                }
            )

    def step(self, action: dict[str, Any]) -> None:
        c = self.c
        owner = self.tenants[action["owner"] % len(self.tenants)]
        foreign = self.tenants[(action["owner"] + 1) % len(self.tenants)]
        role = owner["role"]
        c.workspace = owner["workspace"]
        if action["mode"] == "header":
            for ls in (False, True):
                path = "/langsmith/datasets" if ls else "/api/v1/datasets"
                for header in ("", owner["workspace"], foreign["workspace"], "invalid-uuid"):
                    expected = header_status(owner["workspace"], header or None, langsmith=ls)
                    c.request("GET", path, workspace=header, role=role, status=expected)
            c.hit("header-omitted-matching-foreign-malformed")
        else:
            for path, fields in (
                ("/api/v1/runs/" + c.run_id, {"name": owner["canary"]}),
                ("/langsmith/runs/" + c.run_id, {"name": owner["canary"]}),
                ("/api/v1/feedback/" + owner["feedback"], {"value": owner["canary"]}),
                (
                    "/langsmith/examples/" + owner["example"],
                    {"inputs": {"canary": owner["canary"]}},
                ),
            ):
                result = c.request("GET", path, workspace="", role=role)
                c.check(
                    "same client id remains workspace scoped",
                    fields,
                    {k: result[k] for k in fields},
                )
            for base, key in (
                ("/api/v1/datasets/", "dataset"),
                ("/langsmith/datasets/", "dataset"),
                ("/api/v1/annotation-queues/", "queue"),
                ("/api/v1/projects/", "project"),
            ):
                c.request("GET", base + foreign[key], workspace="", role=role, status=404)
            for path in (
                "/api/v1/datasets",
                "/langsmith/datasets",
                "/api/v1/annotation-queues",
                "/api/v1/workspaces",
            ):
                answer = c.request("GET", path, workspace="", role=role)
                c.check("foreign canary never appears", False, foreign["canary"] in compact(answer))
            c.hit("authenticated-cross-surface-reads")
            c.hit("reused-run-feedback-example-id")

    def cleanup(self) -> None:
        for tenant in self.tenants:
            self.c.request(
                "DELETE",
                "/api/v1/api-keys/" + tenant["key_id"],
                workspace=tenant["workspace"],
                status=204,
            )

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {"mode": c.random.choice(["read", "header"]), "owner": c.random.randrange(5)}
            for _ in range(steps)
        ]
