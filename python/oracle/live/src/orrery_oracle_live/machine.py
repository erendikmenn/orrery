"""Hypothesis state machine over real HTTP, independent expected state and SQL.

Spec: campaign IO 5.2, 6-8. Discovery keeps all divergences; strict mode raises
on the first failure so Hypothesis can shrink its operation sequence.
"""

import re
import time
from collections import Counter
from decimal import Decimal
from pathlib import Path
from typing import Literal, cast
from urllib.parse import urlsplit
from uuid import UUID, uuid4, uuid5

from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import (
    RuleBasedStateMachine,
    precondition,
    rule,
    run_state_machine_as_test,
)

from orrery_oracle.model.canonical import Json, dumps, loads
from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.ids import Segment, build_dotted_order
from orrery_oracle.model.pricing import Price
from orrery_oracle.report.trace_report import LayerCheck

from . import ai_traffic, prices
from .checker import Checker
from .drivers import (
    Answer,
    Driver,
    Operation,
    Request,
    Transport,
    langsmith,
    object_json,
    otlp,
    wire_json,
)
from .failures import write_exception
from .normalize import iso
from .policy import DEFAULT_POLICY, Policy
from .probes import Probes
from .provenance import capture
from .stack import BASE, ENDPOINT, STATE

TRANSPORTS = (
    "single",
    "batch",
    "multipart",
    "gzip",
    "zstd",
    "otlp-json",
    "otlp-protobuf",
)
LANGSMITH_TRANSPORTS = ("single", "batch", "multipart", "gzip", "zstd")
# Seeded global models the priced variant names; each must match a global row.
GLOBAL_MODELS = ("gpt-5.4-nano", "gemini-3.5-flash-lite", "gemini-4-argon")

# IO 2.2: which entry point each request path of a sequence belongs to.
ENTRY_POINTS = (
    (re.compile(r"^/langsmith/runs/multipart$"), "E1"),
    (re.compile(r"^/langsmith/runs/batch$"), "E2"),
    (re.compile(r"^/langsmith/runs(/[^/]+)?$"), "E3"),
    (re.compile(r"^(/langsmith/otel)?/v1/traces$"), "E4"),
    (re.compile(r"^/api/v1/model-prices"), "E12"),
    (re.compile(r"^(/api/v1/projects|/langsmith/sessions)"), "E13"),
)


def entry_point(method: str, path: str) -> str | None:
    """The IO 2.2 entry point a write belongs to; reads and setup belong to none."""
    if method == "GET":
        return None
    bare = path.split("?")[0]
    for pattern, name in ENTRY_POINTS:
        if pattern.match(bare):
            return name
    return None


def reported_cost(variant: int) -> list[Json]:
    """The usage variant reports a cost that is no whole nanodollar: OTLP
    mapping 6 keeps it in `usage_details`, the typed column rounds it."""
    if variant != 8:
        return []
    return [{"key": "llm.cost.total", "value": {"doubleValue": 0.023993399999999998}}]


class Divergence(AssertionError):
    """A model/product boundary failed; its report and operation plan are on disk."""


class Campaign:
    def __init__(
        self,
        directory: Path,
        *,
        strict: bool = False,
        campaign_seed: int = 20261029,
        policy: Policy = DEFAULT_POLICY,
        endpoint: str = ENDPOINT,
    ) -> None:
        if directory.exists() and any(directory.iterdir()):
            raise FileExistsError("campaign output is not empty; choose a fresh --output directory")
        directory.mkdir(parents=True, exist_ok=True)
        self.directory, self.strict, self.seed = directory, strict, campaign_seed
        self.policy = policy
        parsed = urlsplit(endpoint)
        if (
            parsed.scheme != "http"
            or parsed.hostname != "127.0.0.1"
            or not BASE <= (parsed.port or 0) < BASE + 1000
        ):
            raise ValueError("live campaign endpoint must be loopback HTTP in this lane")
        self.endpoint = endpoint
        provenance = capture()
        self.revision = str(provenance["revision"])
        (directory / "provenance.json").write_text(dumps(provenance) + "\n")
        self.probes = Probes(STATE / "blobs")
        self.probes.validate_schema()
        self.driver = Driver(endpoint, directory / "setup.jsonl", "setup")
        self.started = 0
        self.completed = 0
        # Requests the sequences sent (the legacy `operations` key) and the operations
        # those requests decoded into.
        self.operations = 0
        self.decoded = 0
        self.coverage: Counter[str] = Counter()
        # Per entry point of IO 2.2, the completed sequences that sent it a write.
        self.entry_points: Counter[str] = Counter()
        self.findings: dict[str, list[Json]] = {}
        self.global_prices = prices.global_rows(self.driver)
        self.global_models = [
            model
            for model in GLOBAL_MODELS
            if any(prices.matcher(row.model_pattern, model) for row in self.global_prices)
        ]
        if not self.global_models:
            raise RuntimeError("no seeded global price row matches a priced-variant model")

    def workspace(self, driver: Driver, index: int) -> tuple[str, str]:
        """A fresh workspace and project for one sequence, checked against Postgres."""
        workspace = driver.api("POST", "/api/v1/workspaces", body={"name": "oracle-" + uuid4().hex})
        if workspace.status != 201:
            raise RuntimeError("workspace setup failed")
        ws = str(object_json(workspace.body)["id"])
        project = driver.api("POST", "/api/v1/projects", ws, {"name": f"campaign-{index}"})
        if project.status != 201:
            raise RuntimeError("project setup failed")
        pid = str(object_json(project.body)["id"])
        rows = self.probes.postgres("projects", UUID(ws))
        if not any(row["id"] == pid and row["workspace_id"] == ws for row in rows):
            raise RuntimeError("Postgres metadata disagrees with API setup")
        return ws, pid

    def close(self) -> None:
        self.driver.close()
        self.probes.close()

    def summary(self) -> dict[str, Json]:
        return {
            "seed": self.seed,
            "started_sequences": self.started,
            "completed_sequences": self.completed,
            "operations": self.operations,
            "decoded_operations": self.decoded,
            "entry_points": dict(self.entry_points),
            "coverage": dict(self.coverage),
            "divergences": {key: plan for key, plan in self.findings.items()},
        }

    def save(self) -> None:
        (self.directory / "summary.json").write_text(dumps(self.summary()) + "\n")


class TracingMachine(RuleBasedStateMachine):
    def __init__(self, campaign: Campaign) -> None:
        super().__init__()
        self.campaign = campaign
        campaign.started += 1
        self.number = campaign.started
        self.namespace = uuid4()
        self.anchor = time.time_ns() // 1000 - 1_000_000
        self.ids = [uuid5(self.namespace, str(index)) for index in range(3)]
        self.otel_trace = uuid5(self.namespace, "otel")
        self.directory = campaign.directory / f"sequence-{self.number:04d}"
        self.driver = Driver(
            campaign.endpoint,
            self.directory / "ledger.jsonl",
            f"sequence-{self.number}",
        )
        self.checker = Checker(
            self.driver,
            campaign.probes,
            self.directory,
            str(campaign.seed),
            campaign.policy,
            campaign.revision,
        )
        self.sent: list[tuple[Request, str]] = []
        self.workspaces: list[str] = []
        self.projects: list[str] = []
        for index in range(3):
            ws, pid = campaign.workspace(self.driver, index)
            self.workspaces.append(ws)
            self.projects.append(pid)
        # Model price rows by name: the seeded global rows and this sequence's own.
        self.prices: list[Price] = list(campaign.global_prices)
        self.checker.prices = self.prices
        self.price_models = [f"oracle-{self.namespace.hex[:12]}-{n}" for n in range(2)]
        self.lifecycle: str | None = None
        self.entry_points: set[str] = set()

    def fields(
        self,
        slot: int,
        workspace: int,
        kind: str,
        variant: int,
        skew: int,
        threaded: bool = False,
        model: str = "",
        tokens: tuple[int, int, int] = (0, 0, 0),
    ) -> dict[str, Json]:
        rid = self.ids[slot]
        parts = [Segment(self.anchor, self.ids[0])]
        if slot:
            parts.append(Segment(self.anchor + slot, rid))
        fields: dict[str, Json] = {
            "id": str(rid),
            "trace_id": str(self.ids[0]),
            "session_id": self.projects[workspace],
            "start_time": iso(self.anchor + slot),
            "dotted_order": build_dotted_order(tuple(parts)),
            "name": f"run-{slot}",
            "run_type": "llm" if variant == 8 else "chain",
        }
        if slot:
            fields["parent_run_id"] = str(self.ids[0])
        if kind == "end":
            fields["end_time"] = iso(self.anchor + slot + 100_000 + skew)
        text = [
            "plain",
            "canary-" + self.workspaces[workspace],
            "nul\x00tail",
            "lone\ud800tail",
            "a" * 65536,
            "é" * 35000,
            "",
            "error-case",
            "usage",
            "null",
            "priced",
        ][variant]
        fields["inputs" if kind == "post" else "outputs"] = {"text": text}
        fields["tags"] = [] if variant % 2 else ["tag"]
        if threaded:
            fields["extra"] = {"metadata": {"thread_id": "thread-" + str(self.ids[0])}}
        if variant == 6:
            fields.update({"outputs": {}, "name": "", "extra": {"metadata": {}}})
        elif variant == 7:
            fields["error"] = "synthetic-error"
        elif variant == 8:
            fields["outputs"] = {
                "usage_metadata": {
                    "input_tokens": 3,
                    "output_tokens": 5,
                    "input_cost": 0.000001,
                    "output_cost": 0.000002,
                    "total_cost": 0.000003,
                }
            }
        elif variant == 9:
            fields.update(
                {
                    "outputs": None,
                    "inputs": None,
                    "name": None,
                    "tags": None,
                    "error": None,
                }
            )
        elif variant == 10:
            fields["run_type"] = "llm"
            extra = fields.get("extra")
            metadata = object_json(object_json(extra)["metadata"]) if extra else {}
            fields["extra"] = {"metadata": {**metadata, "ls_model_name": model}}
            usage: dict[str, Json] = {
                "input_tokens": tokens[0],
                "output_tokens": tokens[1],
            }
            if tokens[2]:
                usage["input_token_details"] = {"cache_read": min(tokens[2], tokens[0])}
            fields["outputs"] = {"usage_metadata": usage}
        return fields

    def request(self, action: dict[str, Json]) -> tuple[Request, str]:
        slot, workspace = int(str(action["slot"])), int(str(action["workspace"]))
        kind, variant, skew = (
            str(action["kind"]),
            int(str(action["variant"])),
            int(str(action["skew"])),
        )
        transport = cast(Transport, str(action["transport"]))
        priced = action.get("priced")
        model, tokens = "", (0, 0, 0)
        if priced is not None:
            priced_plan = object_json(priced)
            model = self.priced_model(str(priced_plan["model"]), int(str(priced_plan["index"])))
            counts = priced_plan["tokens"]
            assert isinstance(counts, list)
            tokens = (int(str(counts[0])), int(str(counts[1])), int(str(counts[2])))
        fields = self.fields(
            slot,
            workspace,
            kind,
            variant,
            skew,
            threaded=bool(action.get("thread", False)),
            model=model,
            tokens=tokens,
        )
        if transport.startswith("otlp"):
            span: dict[str, Json] = {
                "traceId": self.otel_trace.hex,
                "spanId": self.ids[slot].hex[:16],
                "name": fields["name"] or "",
                "startTimeUnixNano": str((self.anchor + slot) * 1000),
                "attributes": [
                    {
                        "key": "langsmith.trace.session_id",
                        "value": {"stringValue": self.projects[workspace]},
                    },
                    {
                        "key": "langsmith.span.kind",
                        "value": {"stringValue": fields["run_type"]},
                    },
                ],
            }
            if slot:
                span["parentSpanId"] = self.ids[0].hex[:16]
            if kind == "end":
                span["endTimeUnixNano"] = str((self.anchor + slot + 100_000 + skew) * 1000)
            attrs = span["attributes"]
            assert isinstance(attrs, list)
            plan = action.get("ai")
            if plan is not None:
                span["attributes"] = attrs[:1] + ai_traffic.attributes(
                    plan, str(self.ids[0]), self.ids[0].int % 10**9
                )
                return otlp([span], protobuf=transport == "otlp-protobuf"), self.workspaces[
                    workspace
                ]
            attrs.extend(reported_cost(variant))
            if action.get("thread", False):
                attrs.append(
                    {
                        "key": "session.id",
                        "value": {"stringValue": "thread-" + str(self.ids[0])},
                    }
                )
            for field, attr in (("inputs", "input"), ("outputs", "output")):
                if fields.get(field) is not None:
                    attrs.extend(
                        [
                            {
                                "key": attr + ".value",
                                "value": {"stringValue": wire_json(fields[field]).decode()},
                            },
                            {
                                "key": attr + ".mime_type",
                                "value": {"stringValue": "application/json"},
                            },
                        ]
                    )
            return otlp([span], protobuf=transport == "otlp-protobuf"), self.workspaces[workspace]
        op_kind: Literal["post", "patch"] = "post" if kind == "post" else "patch"
        ops = [Operation(op_kind, fields)]
        # Batch and multipart can carry children and parents in the same envelope.
        if action.get("paired") and transport != "single":
            ops.append(Operation("post", self.fields((slot + 1) % 3, workspace, "post", 0, 0)))
        return langsmith(ops, transport), self.workspaces[workspace]

    def priced_model(self, kind: str, index: int) -> str:
        """The model a priced operation names: one of this sequence's own rows, a model
        a seeded global row prices, or one no row prices."""
        if kind == "own":
            return self.price_models[index % len(self.price_models)]
        if kind == "global":
            return self.campaign.global_models[index % len(self.campaign.global_models)]
        return f"oracle-unpriced-{self.namespace.hex[:12]}"

    def step(self, action: dict[str, Json]) -> set[str]:
        """A metadata step (price row or project lifecycle), checked and ledgered."""
        self.checker.plan.append(action)
        self.directory.mkdir(parents=True, exist_ok=True)
        (self.directory / "plan.json").write_text(dumps(list(self.checker.plan)) + "\n")
        try:
            if action["action"] == "price":
                answer, workspace = self.price_step(action)
            else:
                answer, workspace = self.lifecycle_step(action)
            failures = self.checker.finish(answer, workspace)
        except Exception as error:
            write_exception(
                self.directory,
                list(self.checker.plan),
                self.driver.ledger,
                error,
                seed=self.campaign.seed,
                revision=self.campaign.revision,
                endpoint=self.campaign.endpoint,
            )
            raise
        self.campaign.operations += 1
        for signature, plan in self.checker.failures.items():
            self.campaign.findings.setdefault(signature, plan)
        self.campaign.save()
        if self.campaign.strict and failures:
            raise Divergence("; ".join(sorted(failures)))
        return failures

    def price_step(self, action: dict[str, Json]) -> tuple[Answer, str]:
        """E12: a workspace price row (OpenAPI createModelPrice, data-model 9)."""
        checker = self.checker
        checker.steps += 1
        checker.checks = [LayerCheck(0, "pass", note="L0 price row built by the driver")]
        workspace = self.workspaces[int(str(action["workspace"]))]
        index = int(str(action["index"]))
        target = str(action["target"])
        model = (
            self.price_models[index % len(self.price_models)]
            if target == "own"
            else self.campaign.global_models[index % len(self.campaign.global_models)]
        )
        amounts = action["amounts"]
        assert isinstance(amounts, list)
        valid = str(action["valid"])
        body: dict[str, Json] = {
            "model_pattern": "^" + re.escape(model) + "$",
            "input_usd_per_million": Decimal(str(amounts[0])),
            "output_usd_per_million": Decimal(str(amounts[1])),
            "priority": int(str(action["priority"])),
        }
        if Decimal(str(amounts[2])):
            body["input_price_details"] = {"cache_read": Decimal(str(amounts[2]))}
        if valid != "none":
            offset = -3_600_000_000 if valid == "past" else 3_600_000_000
            body["valid_from"] = iso(self.anchor + offset)
        answer = self.driver.api("POST", "/api/v1/model-prices", workspace, body)
        self.entry_points.add("E12")
        self.campaign.coverage["price-" + target + "-" + valid] += 1
        checker.check(1, 201, answer.status, "E12 price row status")
        if answer.status != 201:
            return answer, workspace
        row = object_json(answer.body)
        expected: dict[str, Json] = {
            "workspace_id": workspace,
            "model_pattern": body["model_pattern"],
            "priority": body["priority"],
            "input_usd_per_million": body["input_usd_per_million"],
            "output_usd_per_million": body["output_usd_per_million"],
            "input_price_details": body.get("input_price_details", {}),
            "output_price_details": {},
            "provider": None,
            "valid_from": (None if valid == "none" else timestamp_us(str(body["valid_from"]))),
        }
        observed = {key: row.get(key) for key in expected}
        if isinstance(observed["valid_from"], str):
            observed["valid_from"] = timestamp_us(observed["valid_from"])
        checker.check(6, expected, observed, "E12 stored price row")
        self.prices.append(prices.from_api(row))
        listing = self.driver.api("GET", "/api/v1/model-prices?limit=100", workspace)
        items = object_json(listing.body).get("items", []) if listing.status == 200 else []
        listed = [object_json(item).get("id") for item in items] if isinstance(items, list) else []
        checker.check(6, True, row.get("id") in listed, "E12 price row listed")
        return answer, workspace

    def lifecycle_step(self, action: dict[str, Json]) -> tuple[Answer, str]:
        """E13: a project renamed or deleted, then its old name used again
        (langsmith-compat 4.7, data-model 12.1; same process: at once)."""
        checker = self.checker
        checker.steps += 1
        checker.checks = [LayerCheck(0, "pass", note="L0 lifecycle built by the driver")]
        if self.lifecycle is None:
            self.lifecycle = self.campaign.workspace(self.driver, 9)[0]
        workspace = self.lifecycle
        operation, via = str(action["op"]), str(action["via"])
        self.campaign.coverage["lifecycle-" + operation + "-" + via] += 1
        # The runs that name the project by name are single creates (E3).
        self.entry_points.update(("E13", "E3"))
        name = f"life-{self.namespace.hex[:12]}-{checker.steps}"
        if via == "api":
            created = self.driver.api("POST", "/api/v1/projects", workspace, {"name": name})
            checker.check(1, 201, created.status, "E13 project create status")
        else:
            created = self.driver.api("POST", "/langsmith/sessions", workspace, {"name": name})
            checker.check(1, 200, created.status, "E13 session create status")
        if created.status not in (200, 201):
            return created, workspace
        project = str(object_json(created.body)["id"])

        def run(label: str) -> str:
            rid = uuid5(self.namespace, f"{label}-{checker.steps}")
            start = time.time_ns() // 1000
            body: dict[str, Json] = {
                "id": str(rid),
                "trace_id": str(rid),
                "session_name": name,
                "name": label,
                "run_type": "chain",
                "start_time": iso(start),
                "dotted_order": build_dotted_order((Segment(start, rid),)),
                "inputs": {"label": label},
            }
            sent = self.driver.send(langsmith([Operation("post", body)], "single"), workspace)
            checker.check(1, 202, sent.status, "E13 run by name status")
            return str(rid)

        def project_of(rid: str) -> Json:
            answer = self.driver.detail(workspace, rid, native=True)
            return object_json(answer.body).get("project_id") if answer.status == 200 else None

        first = run("before")
        checker.check(6, project, project_of(first), "E13 name resolves to the project")
        if operation == "rename":
            renamed = name + "-renamed"
            if via == "api":
                changed = self.driver.send(
                    Request(
                        "PATCH",
                        "/api/v1/projects/" + project,
                        wire_json({"name": renamed}),
                        "metadata",
                        {"content-type": "application/merge-patch+json"},
                    ),
                    workspace,
                )
            else:
                changed = self.driver.api(
                    "PATCH",
                    "/langsmith/sessions/" + project,
                    workspace,
                    {
                        "name": renamed,
                        "description": None,
                        "extra": None,
                        "end_time": None,
                    },
                )
            checker.check(1, 200, changed.status, "E13 rename status")
        else:
            path = ("/api/v1/projects/" if via == "api" else "/langsmith/sessions/") + project
            changed = self.driver.api("DELETE", path, workspace)
            checker.check(1, 204, changed.status, "E13 delete status")
        second = run("after")
        successor = project_of(second)
        checker.check(6, True, successor not in (None, project), "E13 old name is a new project")
        if isinstance(successor, str):
            answer = self.driver.api("GET", "/api/v1/projects/" + successor, workspace)
            body = object_json(answer.body) if answer.status == 200 else {}
            checker.check(6, name, body.get("name"), "E13 new project takes the old name")
        checker.check(6, project, project_of(first), "E13 earlier run keeps its project")
        old = self.driver.api("GET", "/api/v1/projects/" + project, workspace)
        if operation == "rename":
            body = object_json(old.body) if old.status == 200 else {}
            checker.check(6, [200, renamed], [old.status, body.get("name")], "E13 renamed")
        else:
            checker.check(6, 404, old.status, "E13 deleted project reads 404")
        return changed, workspace

    def perform(self, action: dict[str, Json]) -> set[str]:
        if action.get("action") in ("price", "lifecycle"):
            return self.step(action)
        self.checker.plan.append(action)
        if action.get("action") == "resend" and self.sent:
            request, workspace = self.sent[int(str(action["index"])) % len(self.sent)]
            self.campaign.coverage["resend"] += 1
        elif action.get("action") == "deliver":
            request, workspace = self.request(action)
            self.campaign.coverage[str(action["transport"])] += 1
            self.campaign.coverage["variant-" + str(action["variant"])] += 1
            self.campaign.coverage["kind-" + str(action["kind"])] += 1
            self.campaign.coverage["workspace-" + str(action["workspace"])] += 1
            if action.get("ai") is not None:
                self.campaign.coverage.update(ai_traffic.coverage(action["ai"]))
        else:
            return set()
        self.directory.mkdir(parents=True, exist_ok=True)
        (self.directory / "plan.json").write_text(dumps(list(self.checker.plan)) + "\n")
        self.sent.append((request, workspace))
        point = entry_point(request.method, request.path)
        if point:
            self.entry_points.add(point)
        self.campaign.decoded += len(request.operations())
        try:
            failures = self.checker.exchange(request, workspace)
        except Exception as error:
            write_exception(
                self.directory,
                list(self.checker.plan),
                self.driver.ledger,
                error,
                seed=self.campaign.seed,
                revision=self.campaign.revision,
                endpoint=self.campaign.endpoint,
            )
            raise
        if self.checker.steps % 10 == 0:
            self.checker.sweep(
                self.workspaces,
                self.projects,
                [str(self.ids[0]), str(self.otel_trace)],
                self.anchor,
            )
        self.campaign.operations += 1
        self.campaign.coverage.update(
            {"corner-" + name: count for name, count in self.checker.corners.items()}
        )
        self.checker.corners.clear()
        for signature, plan in self.checker.failures.items():
            self.campaign.findings.setdefault(signature, plan)
        self.campaign.save()
        if self.campaign.strict and failures:
            raise Divergence("; ".join(sorted(failures)))
        return failures

    @rule(
        slot=st.integers(0, 2),
        workspace=st.integers(0, 2),
        kind=st.sampled_from(("post", "update", "end")),
        transport=st.sampled_from(TRANSPORTS),
        variant=st.integers(0, 9),
        skew=st.sampled_from((-200_000, 0, 600_000_000)),
        paired=st.booleans(),
        threaded=st.booleans(),
    )
    def deliver(
        self,
        slot: int,
        workspace: int,
        kind: str,
        transport: str,
        variant: int,
        skew: int,
        paired: bool,
        threaded: bool,
    ) -> None:
        self.perform(
            {
                "action": "deliver",
                "slot": slot,
                "workspace": workspace,
                "kind": kind,
                "transport": transport,
                "variant": variant,
                "skew": skew,
                "paired": paired,
                "thread": threaded,
            }
        )

    @rule(
        slot=st.integers(0, 2),
        workspace=st.integers(0, 2),
        kind=st.sampled_from(("post", "update", "end")),
        transport=st.sampled_from(("otlp-json", "otlp-protobuf")),
        skew=st.sampled_from((-200_000, 0, 600_000_000)),
        plan=ai_traffic.plans(),
    )
    def deliver_ai(
        self,
        slot: int,
        workspace: int,
        kind: str,
        transport: str,
        skew: int,
        plan: dict[str, Json],
    ) -> None:
        self.perform(
            {
                "action": "deliver",
                "slot": slot,
                "workspace": workspace,
                "kind": kind,
                "transport": transport,
                "variant": 0,
                "skew": skew,
                "paired": False,
                "thread": False,
                "ai": plan,
            }
        )

    @rule(
        slot=st.integers(0, 2),
        workspace=st.integers(0, 2),
        kind=st.sampled_from(("post", "update", "end")),
        transport=st.sampled_from(LANGSMITH_TRANSPORTS),
        model=st.sampled_from(("own", "global", "unpriced")),
        index=st.integers(0, 3),
        tokens=st.tuples(st.integers(0, 2_000_000), st.integers(0, 500_000), st.integers(0, 3_000)),
    )
    def deliver_priced(
        self,
        slot: int,
        workspace: int,
        kind: str,
        transport: str,
        model: str,
        index: int,
        tokens: tuple[int, int, int],
    ) -> None:
        """E12: an LLM run that states a model and tokens but no cost (data-model 9)."""
        self.perform(
            {
                "action": "deliver",
                "slot": slot,
                "workspace": workspace,
                "kind": kind,
                "transport": transport,
                "variant": 10,
                "skew": 0,
                "paired": False,
                "thread": False,
                "priced": {"model": model, "index": index, "tokens": list(tokens)},
            }
        )

    @rule(
        workspace=st.integers(0, 2),
        row=st.sampled_from(("own", "global")),
        index=st.integers(0, 3),
        priority=st.integers(-1, 2),
        valid=st.sampled_from(("none", "past", "future")),
        amounts=st.tuples(
            st.sampled_from(("0", "0.15", "1.25", "3", "15.123456789")),
            st.sampled_from(("0", "0.6", "2.5", "10", "75.000000001")),
            st.sampled_from(("0", "0.03", "0.3")),
        ),
    )
    def add_price(
        self,
        workspace: int,
        row: str,
        index: int,
        priority: int,
        valid: str,
        amounts: tuple[str, str, str],
    ) -> None:
        """E12: a workspace price row; later events price with it, earlier ones keep
        their costs (data-model 9, IO K4)."""
        self.perform(
            {
                "action": "price",
                "workspace": workspace,
                "target": row,
                "index": index,
                "priority": priority,
                "valid": valid,
                "amounts": list(amounts),
            }
        )

    @rule(
        op=st.sampled_from(("rename", "delete")),
        via=st.sampled_from(("api", "langsmith")),
    )
    def project_lifecycle(self, op: str, via: str) -> None:
        """E13: a project renamed or deleted, then its old name sent again."""
        self.perform({"action": "lifecycle", "op": op, "via": via})

    @precondition(lambda self: bool(self.sent))
    @rule(index=st.integers(0, 20))
    def resend(self, index: int) -> None:
        if self.sent:
            self.perform({"action": "resend", "index": index})

    def teardown(self) -> None:
        try:
            if self.sent:
                self.checker.sweep(
                    self.workspaces,
                    self.projects,
                    [str(self.ids[0]), str(self.otel_trace)],
                    self.anchor,
                )
                for signature, plan in self.checker.failures.items():
                    self.campaign.findings.setdefault(signature, plan)
                self.campaign.completed += 1
                self.campaign.entry_points.update(self.entry_points)
                self.campaign.save()
                if self.campaign.strict and self.checker.failures:
                    raise Divergence("; ".join(sorted(self.checker.failures)))
        except Divergence:
            raise
        except Exception as error:
            write_exception(
                self.directory,
                list(self.checker.plan),
                self.driver.ledger,
                error,
                seed=self.campaign.seed,
                revision=self.campaign.revision,
                endpoint=self.campaign.endpoint,
            )
            raise
        finally:
            self.campaign.coverage["read-503-retried"] += self.driver.unavailable
            self.driver.close()
            self.campaign.probes.forget([*self.workspaces, *filter(None, [self.lifecycle])])
        super().teardown()


def run(campaign: Campaign, sequences: int, steps: int) -> None:
    class BoundMachine(TracingMachine):
        def __init__(self) -> None:
            super().__init__(campaign)

    run_state_machine_as_test(
        seed(campaign.seed)(BoundMachine),
        settings=settings(
            max_examples=sequences,
            stateful_step_count=steps,
            deadline=None,
            database=None,
            phases=(Phase.generate, Phase.shrink) if campaign.strict else (Phase.generate,),
            suppress_health_check=(HealthCheck.too_slow,),
        ),
    )


def replay(campaign: Campaign, plan: list[Json]) -> set[str]:
    machine = TracingMachine(campaign)
    try:
        for action in plan:
            machine.perform(object_json(action))
    finally:
        machine.teardown()
    return set(machine.checker.failures)


def minimize(campaign: Campaign, signature: str, plan: list[Json]) -> list[Json]:
    """Delete operations and simplify parameters, retaining this exact failing boundary."""
    result = list(plan)
    changed = True
    while changed:
        changed = False
        for index in range(len(result)):
            candidate = result[:index] + result[index + 1 :]
            if candidate and signature in replay(campaign, candidate):
                result, changed = candidate, True
                break
    for index, value in enumerate(result):
        action = object_json(value)
        if action.get("action") != "deliver":
            continue
        for key, replacement in (
            ("variant", 0),
            ("slot", 0),
            ("workspace", 0),
            ("skew", 0),
            ("paired", False),
            ("kind", "post"),
            ("transport", "single"),
        ):
            candidate = list(result)
            candidate[index] = {**object_json(result[index]), key: replacement}
            if candidate != result and signature in replay(campaign, candidate):
                result = candidate
        if object_json(result[index]).get("ai") is not None:
            for key, empty in ai_traffic.EMPTY_PLAN.items():
                current = object_json(object_json(result[index])["ai"])
                candidate = list(result)
                candidate[index] = {
                    **object_json(result[index]),
                    "ai": {**current, key: empty},
                }
                if candidate != result and signature in replay(campaign, candidate):
                    result = candidate
    return result


def load_plan(path: Path) -> list[Json]:
    value = loads(path.read_text())
    if not isinstance(value, list):
        raise ValueError("repro must contain an operation array")
    return value
