"""Hypothesis state machine over real HTTP, independent expected state and SQL.

Spec: campaign IO 5.2, 6-8. Discovery keeps all divergences; strict mode raises
on the first failure so Hypothesis can shrink its operation sequence.
"""

import time
from collections import Counter
from pathlib import Path
from typing import Literal, cast
from urllib.parse import urlsplit
from uuid import UUID, uuid4, uuid5

from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, precondition, rule, run_state_machine_as_test

from orrery_oracle.model.canonical import Json, dumps, loads
from orrery_oracle.model.ids import Segment, build_dotted_order

from . import ai_traffic
from .checker import Checker
from .drivers import Driver, Operation, Request, Transport, langsmith, object_json, otlp, wire_json
from .failures import write_exception
from .normalize import iso
from .policy import DEFAULT_POLICY, Policy
from .probes import Probes
from .provenance import capture
from .stack import BASE, ENDPOINT, STATE

TRANSPORTS = ("single", "batch", "multipart", "gzip", "zstd", "otlp-json", "otlp-protobuf")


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
        self.workspaces: list[str] = []
        self.projects: list[str] = []
        self.started = 0
        self.completed = 0
        self.operations = 0
        self.coverage: Counter[str] = Counter()
        self.findings: dict[str, list[Json]] = {}
        for index in range(3):
            workspace = self.driver.api(
                "POST", "/api/v1/workspaces", body={"name": "oracle-" + uuid4().hex}
            )
            if workspace.status != 201:
                raise RuntimeError("workspace setup failed")
            ws = str(object_json(workspace.body)["id"])
            project = self.driver.api("POST", "/api/v1/projects", ws, {"name": f"campaign-{index}"})
            if project.status != 201:
                raise RuntimeError("project setup failed")
            pid = str(object_json(project.body)["id"])
            rows = self.probes.postgres("projects", UUID(ws))
            if not any(row["id"] == pid and row["workspace_id"] == ws for row in rows):
                raise RuntimeError("Postgres metadata disagrees with API setup")
            self.workspaces.append(ws)
            self.projects.append(pid)

    def close(self) -> None:
        self.driver.close()
        self.probes.close()

    def summary(self) -> dict[str, Json]:
        return {
            "seed": self.seed,
            "started_sequences": self.started,
            "completed_sequences": self.completed,
            "operations": self.operations,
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
            campaign.endpoint, self.directory / "ledger.jsonl", f"sequence-{self.number}"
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

    def fields(
        self, slot: int, workspace: int, kind: str, variant: int, skew: int, threaded: bool = False
    ) -> dict[str, Json]:
        rid = self.ids[slot]
        parts = [Segment(self.anchor, self.ids[0])]
        if slot:
            parts.append(Segment(self.anchor + slot, rid))
        fields: dict[str, Json] = {
            "id": str(rid),
            "trace_id": str(self.ids[0]),
            "session_id": self.campaign.projects[workspace],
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
            "canary-" + self.campaign.workspaces[workspace],
            "nul\x00tail",
            "lone\ud800tail",
            "a" * 65536,
            "é" * 35000,
            "",
            "error-case",
            "usage",
            "null",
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
                {"outputs": None, "inputs": None, "name": None, "tags": None, "error": None}
            )
        return fields

    def request(self, action: dict[str, Json]) -> tuple[Request, str]:
        slot, workspace = int(str(action["slot"])), int(str(action["workspace"]))
        kind, variant, skew = (
            str(action["kind"]),
            int(str(action["variant"])),
            int(str(action["skew"])),
        )
        transport = cast(Transport, str(action["transport"]))
        fields = self.fields(
            slot, workspace, kind, variant, skew, threaded=bool(action.get("thread", False))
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
                        "value": {"stringValue": self.campaign.projects[workspace]},
                    },
                    {"key": "langsmith.span.kind", "value": {"stringValue": fields["run_type"]}},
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
                return otlp(
                    [span], protobuf=transport == "otlp-protobuf"
                ), self.campaign.workspaces[workspace]
            attrs.extend(reported_cost(variant))
            if action.get("thread", False):
                attrs.append(
                    {"key": "session.id", "value": {"stringValue": "thread-" + str(self.ids[0])}}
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
            return otlp([span], protobuf=transport == "otlp-protobuf"), self.campaign.workspaces[
                workspace
            ]
        op_kind: Literal["post", "patch"] = "post" if kind == "post" else "patch"
        ops = [Operation(op_kind, fields)]
        # Batch and multipart can carry children and parents in the same envelope.
        if action.get("paired") and transport != "single":
            ops.append(Operation("post", self.fields((slot + 1) % 3, workspace, "post", 0, 0)))
        return langsmith(ops, transport), self.campaign.workspaces[workspace]

    def perform(self, action: dict[str, Json]) -> set[str]:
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
                self.campaign.workspaces,
                self.campaign.projects,
                [str(self.ids[0]), str(self.otel_trace)],
                self.anchor,
            )
        self.campaign.operations += 1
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
        self, slot: int, workspace: int, kind: str, transport: str, skew: int, plan: dict[str, Json]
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

    @precondition(lambda self: bool(self.sent))
    @rule(index=st.integers(0, 20))
    def resend(self, index: int) -> None:
        if self.sent:
            self.perform({"action": "resend", "index": index})

    def teardown(self) -> None:
        try:
            if self.sent:
                self.checker.sweep(
                    self.campaign.workspaces,
                    self.campaign.projects,
                    [str(self.ids[0]), str(self.otel_trace)],
                    self.anchor,
                )
                for signature, plan in self.checker.failures.items():
                    self.campaign.findings.setdefault(signature, plan)
                self.campaign.completed += 1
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
            self.driver.close()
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
