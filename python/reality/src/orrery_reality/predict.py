"""Run the oracle on real wire bytes: ledger v1 in, a layer report L0-L15 out.

This drives the oracle's own decoder, normalizer, merge and read checks and
changes none of them. The live normalizer refuses fields outside its declared
subset, so a real operation is first narrowed to that subset, and every field
removed on the way is counted as a coverage gap. A difference in a field the
oracle has no model for is listed the same way. Any other difference is a
failure: the oracle is never adjusted to fit a result.
"""

import base64
import re
from collections import Counter
from collections.abc import Iterable
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

import httpx
from orrery_oracle_live.aggregates import stats, subset, threads
from orrery_oracle_live.checker import Checker
from orrery_oracle_live.drivers import Driver, Operation, object_json
from orrery_oracle_live.metrics import counts
from orrery_oracle_live.normalize import SCALARS, iso, normalize
from orrery_oracle_live.probes import Probes

from orrery_oracle.ledger import attempts, decode
from orrery_oracle.model.canonical import Json, dumps, loads
from orrery_oracle.model.events import Envelope
from orrery_oracle.model.merge import MergedRun, merge_all
from orrery_oracle.model.offload import PAYLOAD_FIELDS
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import LayerCheck, TraceReport, compare, diff

from .difference import ORDER_ONLY
from .orrery_api import patient_client
from .recorder import operations_of
from .stack import BLOBS, CLICKHOUSE_PORT, ENDPOINT, PROBE_USER

# The oracle models mapping rules 1 and refuses any other, so that nobody uses it on a
# version nobody read. These are the versions read so far, per protocol family: 2 keeps
# number tokens, which the oracle always predicted (G1), and 3 (counts spelled as decimals),
# 4 (feedback companions) and 5 (OTLP `ai.*`) touch nothing this traffic sends. A new
# version stops here until it has been read too.
REVIEWED_RULES = {"langsmith": 4, "otlp": 5}
RUN_PROTOCOLS = (
    "langsmith-multipart",
    "langsmith-batch",
    "langsmith-run",
    "langsmith-patch",
    "otlp-http-protobuf",
    "otlp-http-json",
)
LANGSMITH_FIELDS = {
    "id",
    "trace_id",
    "session_id",
    "start_time",
    "end_time",
    "tags",
    *SCALARS,
    *PAYLOAD_FIELDS,
}
# The oracle's `stored` compares JSON semantically, so it respells an `error` read back that
# is JSON text, and leaves the prediction, which is a plain string, as it is (RL-016).
ORACLE_RESPELLS_ERROR = "the oracle respelled an error that is JSON text"
# Differences in these fields mean the oracle has no model yet, with the reason.
COMMON_GAPS = {
    "first_token_time": "live normalizer does not derive first-token time",
    "first_token_p50_ms": "follows first_token_time; the live stats helper fixes it to null",
    "latency_p50_ms": "oracle interpolates in exact decimals, the contract names no precision",
    "latency_p99_ms": "oracle interpolates in exact decimals, the contract names no precision",
}
LANGSMITH_GAPS = {
    **COMMON_GAPS,
    "total_cost": "oracle keeps a producer cost as sent and applies no price table",
    "prompt_cost": "live normalizer applies no price table",
    "completion_cost": "live normalizer applies no price table",
}
OTLP_GAPS = {
    **COMMON_GAPS,
    "run_type": "live normalizer reads only langsmith.span.kind, not gen_ai.operation.name",
    "model": "live normalizer has no OTLP model attribute table",
    "provider": "live normalizer has no OTLP provider attribute table",
    "inputs": "live normalizer reads only input.value, not gen_ai.input.messages",
    "outputs": "live normalizer reads only output.value, not gen_ai.output.messages",
    "inputs_preview": "follows inputs",
    "outputs_preview": "follows outputs",
    "extra": "live normalizer has no OTLP invocation_params or metadata assembly",
    "metadata": "live normalizer assembles no OTLP metadata",
    "attributes": "live normalizer keeps only span attributes, not resource, scope or kind",
    "thread_id": "live normalizer reads only session.id, not gen_ai.conversation.id",
    "events": "live normalizer does not model span events",
    "links": "live normalizer does not model span links",
    "error": "live normalizer does not model span status",
    "status": "follows error",
    "error_ref": "follows error",
    "error_preview": "follows error",
    "error_count": "follows error",
    "error_rate": "follows error",
    "inputs_ref": "follows inputs",
    "outputs_ref": "follows outputs",
    "usage_details": "only string and integer attributes reach the usage model",
    "total_cost": "doubles are outside the live normalizer's attribute subset",
    "prompt_cost": "doubles are outside the live normalizer's attribute subset",
    "completion_cost": "doubles are outside the live normalizer's attribute subset",
    "prompt_tokens": "rollups count model runs, which the oracle cannot recognize here",
    "completion_tokens": "rollups count model runs, which the oracle cannot recognize here",
    "total_tokens": "rollups count model runs, which the oracle cannot recognize here",
}


class RealProbes(Probes):
    """The oracle's read-only probes, pointed at this workflow's own stack."""

    def __init__(self, blobs: Path = BLOBS) -> None:
        super().__init__(blobs)
        self.ch.close()
        self.ch = httpx.Client(
            base_url=f"http://127.0.0.1:{CLICKHOUSE_PORT}",
            trust_env=False,
            auth=(PROBE_USER, ""),
            timeout=30,
        )


def narrow_langsmith(op: Operation, project_id: str) -> tuple[Operation, list[str]]:
    """Resolve the project, as the SDK names it, and drop what the model does not declare."""
    removed = sorted(op.fields.keys() - LANGSMITH_FIELDS)
    fields = {key: value for key, value in op.fields.items() if key in LANGSMITH_FIELDS}
    fields["session_id"] = project_id
    return Operation(op.kind, fields), removed


def narrow_span(op: Operation, project_id: str) -> tuple[Operation, list[str]]:
    """Keep string and integer attributes; only those are in the declared OTLP subset."""
    fields = dict(op.fields)
    kept: list[Json] = []
    removed: list[str] = []
    attributes = fields.get("attributes", [])
    for item in attributes if isinstance(attributes, list) else []:
        entry = object_json(item)
        value = object_json(entry["value"])
        if "stringValue" in value or "intValue" in value:
            kept.append(entry)
        else:
            kinds = ",".join(sorted(value)) or "empty"
            removed.append(f"attribute {entry['key']} ({kinds})")
    if not any(object_json(item)["key"] == "langsmith.trace.session_id" for item in kept):
        kept.append(
            {"key": "langsmith.trace.session_id", "value": {"stringValue": project_id}},
        )
        removed.append("project named outside the span, resolved by the bridge")
    fields["attributes"] = kept
    removed += [f"span field {key}" for key in fields if key in ("events", "links", "status")]
    return Operation("span", fields), removed


def field_of(pointer: str) -> str:
    """The stored field a JSON pointer names, without row positions."""
    parts = [part for part in pointer.split("/") if part and not part.isdigit()]
    return parts[0] if parts else ""


@dataclass(frozen=True)
class Outcome:
    report: dict[str, Json]
    coverage_gaps: dict[str, int]
    unmodeled_input: dict[str, int]


def respelled_error(expected: Json, observed: Json) -> bool:
    """The same `error` text but for the spelling the oracle's own read gave it."""
    if not (isinstance(expected, dict) and isinstance(observed, dict)):
        return False
    left, right = expected.get("error"), observed.get("error")
    if not (isinstance(left, str) and isinstance(right, str)):
        return False
    try:
        return bool(loads(left) == loads(right))
    except ValueError:
        return False


def same_members(expected: Json, observed: Json) -> bool:
    """Two lists holding the same things in another order."""
    if not (isinstance(expected, list) and isinstance(observed, list)):
        return False
    return expected != observed and Counter(map(dumps, expected)) == Counter(map(dumps, observed))


def judged(
    layer: int, expected: Json, observed: Json, note: str, gaps: dict[str, str], list_of: str = ""
) -> tuple[LayerCheck, set[str]]:
    """One comparison's verdict, with the fields that excused it.

    A difference is a gap only if each of its paths names a field the oracle has no model
    for. A status, or a position in a list of ids, names no field, so it stays a failure:
    the check itself must say what such a list stands for, with `list_of`.
    """
    result = compare(layer, expected, observed, note=note)
    if result.status != "fail":
        return result, set()
    fields = {
        field_of(str(object_json(item)["path"])) or list_of for item in diff(expected, observed)
    }
    if fields == {"error"} and respelled_error(expected, observed):
        note += "; " + ORACLE_RESPELLS_ERROR
        return LayerCheck(layer, "spec_gap", expected, observed, note), fields
    if fields and fields <= gaps.keys():
        note += "; no oracle model for: " + ",".join(sorted(fields))
        return LayerCheck(layer, "spec_gap", expected, observed, note), fields
    if same_members(expected, observed):
        return LayerCheck(layer, "fail", expected, observed, f"{note}; {ORDER_ONLY}"), set()
    return result, set()


def reviewed_rules(protocol: str) -> int:
    return REVIEWED_RULES["otlp" if protocol.startswith("otlp") else "langsmith"]


def as_modeled(envelope: Envelope, protocol: str) -> Envelope:
    """What the oracle can read; any other version goes to it unchanged, and it refuses."""
    if envelope.mapping_rules == reviewed_rules(protocol):
        return replace(envelope, mapping_rules=1)
    return envelope


class RealChecker(Checker):
    def __init__(
        self,
        driver: Driver,
        probes: Probes,
        directory: Path,
        gaps: dict[str, str],
        revision: str,
    ) -> None:
        super().__init__(driver, probes, directory, "real-traffic", revision=revision)
        self.gaps = gaps
        self.gap_hits: Counter[str] = Counter()
        self.unmodeled: Counter[str] = Counter()
        self.touched: set[tuple[str, str]] = set()
        self.first_us: int | None = None
        self.last_us: int | None = None

    def check(
        self, layer: int, expected: Json, observed: Json, note: str, list_of: str = ""
    ) -> None:
        result, excused = judged(layer, expected, observed, note, self.gaps, list_of)
        self.gap_hits.update(excused)
        self.checks.append(result)

    def deliver(self, row: dict[str, Any], workspace: str, project_id: str, narrow: Any) -> None:
        """Everything that happened to one recorded send, without sending it again."""
        body = base64.b64decode(str(row["body_b64"]))
        headers = {str(key): str(value) for key, value in object_json(row["headers"]).items()}
        protocol, path, method = str(row["protocol"]), str(row["path"]), str(row["method"])
        ops = operations_of(method, path, protocol, body, headers)
        self.check(
            1, 200 if protocol.startswith("otlp") else 202, row.get("status"), "C1 response status"
        )
        try:
            archived = self.probes.archive(workspace, body)
            envelope = archived.envelope
            envelope.validate_observation(int(row["sent_at_us"]), int(row["acked_at_us"]))
        except (ValueError, OSError) as error:
            self.check(2, "one valid matching archive and envelope", str(error), "C1/O9 archive")
            return
        self.check(
            2,
            {
                "protocol": protocol,
                "path": path,
                "count": len(ops),
                "mapping_rules": reviewed_rules(protocol),
                "encoding": headers.get("content-encoding"),
            },
            {
                "protocol": archived.protocol,
                "path": archived.path,
                "count": envelope.seq_count,
                "mapping_rules": envelope.mapping_rules,
                "encoding": archived.content_encoding,
            },
            "C1/C2/O9 archive",
        )
        for index, op in enumerate(ops):
            narrowed, removed = narrow(op, project_id)
            self.unmodeled.update(removed)
            prediction = normalize(narrowed, as_modeled(envelope, protocol), index)
            self.predictions.append(prediction)
            identity = prediction.event.identity
            self.touched.add((workspace, str(identity.trace_id)))
            self.first_us = min(self.first_us or identity.start_us, identity.start_us)
            self.last_us = max(self.last_us or identity.start_us, identity.start_us)
        expected: list[Json] = sorted(
            [
                {"event_id": str(p.event.event_id), "workspace_id": workspace, "seq": p.event.seq}
                for p in self.predictions
                if p.event.request_id == envelope.request_id
            ],
            key=lambda value: str(object_json(value)["event_id"]),
        )
        observed: list[Json] = list(
            self.probes.clickhouse("request", request=str(envelope.request_id))
        )
        self.check(
            3,
            expected,
            sorted(observed, key=lambda value: str(object_json(value)["event_id"])),
            "C3/C4/T2 request rows",
        )

    def runs(self, workspace: str) -> list[MergedRun]:
        return list(
            merge_all(
                (
                    p.event
                    for p in self.predictions
                    if str(p.event.identity.workspace_id) == workspace
                ),
                self.merge_policy,
            ).values()
        )

    def queries(self, workspace: str, project_id: str) -> None:
        """L9: limit-1 paging over everything, and roots only, from the merged model."""
        assert self.first_us is not None
        assert self.last_us is not None
        runs = self.runs(workspace)
        for mode in ("all", "roots"):
            members = [r for r in runs if mode == "all" or r.derived["is_root"]]
            wanted: list[Json] = [
                str(run.identity.run_id)
                for run in sorted(
                    members,
                    key=lambda run: (run.identity.start_us, run.identity.run_id.bytes),
                    reverse=True,
                )
            ]
            query: dict[str, Json] = {
                "project_ids": [project_id],
                "time_range": {"from": iso(self.first_us - 1), "to": iso(self.last_us + 1)},
                "sort": {"field": "start_time", "direction": "desc"},
                "limit": 50,
            }
            if mode == "roots":
                query["root_only"] = True
            found: list[Json] = []
            for _ in range(len(members) + 2):
                answer = self.driver.query(workspace, query, native=True)
                self.check(9, 200, answer.status, "D3 native query status")
                page = object_json(answer.body) if answer.status == 200 else {}
                items = page.get("items", [])
                if isinstance(items, list):
                    found.extend(object_json(item).get("id") for item in items)
                cursor = page.get("next_cursor")
                if not isinstance(cursor, str):
                    break
                query["cursor"] = cursor
            self.check(9, wanted, found, "D3/D4 native query " + mode)

    def aggregates(self, workspace: str, project_id: str) -> None:
        """L10 over the real time span; the live helper assumes a ten-microsecond window."""
        assert self.first_us is not None
        assert self.last_us is not None
        runs = self.runs(workspace)
        window = f"from={iso(self.first_us - 1)}&to={iso(self.last_us + 1)}"
        for root_only in ("true", "false"):
            answer = self.driver.api(
                "GET",
                f"/api/v1/projects/{project_id}/stats?{window}&interval=1h&root_only={root_only}",
                workspace,
            )
            self.check(10, 200, answer.status, "D6 stats status")
            body = object_json(answer.body) if answer.status == 200 else {}
            expected = stats(runs, root_only=root_only == "true")
            observed = object_json(body.get("totals", {}))
            self.check(10, expected, subset(observed, expected), "K3/D6 project totals")
        answer = self.driver.api(
            "POST",
            f"/api/v1/projects/{project_id}/threads/query",
            workspace,
            {"time_range": {"from": iso(self.first_us - 1), "to": iso(self.last_us + 1)}},
        )
        self.check(10, 200, answer.status, "D5 threads query status")
        items = object_json(answer.body).get("items", []) if answer.status == 200 else []
        rows = {
            str(object_json(row)["thread_id"]): object_json(row)
            for row in (items if isinstance(items, list) else [])
        }
        expected_threads = threads(runs)
        members: tuple[list[Json], list[Json]] = (
            list(sorted(expected_threads)),
            list(sorted(rows)),
        )
        self.check(10, members[0], members[1], "D5 thread membership", list_of="thread_id")
        for name, exp in expected_threads.items():
            self.check(10, exp, subset(rows.get(name, {}), exp), "K3/D5 thread summary")


def _unchecked(reasons: Iterable[tuple[int, str]]) -> tuple[LayerCheck, ...]:
    return tuple(LayerCheck(layer, "unchecked", note=note) for layer, note in reasons)


def metric_counts(endpoint: str = ENDPOINT) -> dict[str, int]:
    driver = Driver(endpoint, Path("/dev/null"), "metrics")
    try:
        return counts(driver)
    finally:
        driver.close()


def predict(
    ledger: Path,
    channel: str,
    workspace: str,
    project_id: str,
    directory: Path,
    revision: str,
    metrics_before: dict[str, int],
    metrics_after: dict[str, int],
) -> Outcome:
    """Replay one channel's ledger through the oracle and write its report."""
    otlp = channel != "langsmith"
    probes = RealProbes()
    driver = Driver(ENDPOINT, directory / f"oracle-reads-{channel}.jsonl", channel)
    driver.client.close()
    driver.client = patient_client(ENDPOINT, 30)
    checker = RealChecker(
        driver, probes, directory, OTLP_GAPS if otlp else LANGSMITH_GAPS, revision
    )
    try:
        records = decode(ledger.read_text(encoding="utf-8"))
        rows = [row for row in attempts(records) if row.get("protocol") in RUN_PROTOCOLS]
        checks = [LayerCheck(0, "pass", note=f"{len(rows)} recorded sends decoded from wire bytes")]
        checker.checks = []
        operation_total = 0
        for row in rows:
            before = len(checker.predictions)
            checker.deliver(
                dict(row), workspace, project_id, narrow_span if otlp else narrow_langsmith
            )
            operation_total += len(checker.predictions) - before
        for owner, trace_id in sorted(checker.touched):
            checker.trace(owner, trace_id)
        checker.queries(workspace, project_id)
        checker.aggregates(workspace, project_id)
        delta = {
            key: metrics_after.get(key, 0) - metrics_before.get(key, 0) for key in metrics_after
        }
        checker.check(
            13,
            {"accepted": operation_total, "duplicate": 0, "rejected": 0},
            {key: delta.get(key, 0) for key in ("accepted", "duplicate", "rejected")},
            "C5 operation metrics",
        )
        report = TraceReport(
            channel,
            "Real traffic through the oracle",
            [],
            (
                *checks,
                *checker.checks,
                *_unchecked(
                    (
                        (11, "a plain tracing run schedules no jobs"),
                        (12, "a plain tracing run schedules no jobs"),
                        (14, "archive replay is not run on this path"),
                        (15, "log conservation is not checked on this path"),
                    )
                ),
            ),
            f"uv run --directory python --locked orrery-reality predict {ledger}",
            str(ledger),
            workspace_id=workspace,
            seed="real-traffic",
            lane="real-llm",
            commit=revision,
        )
        value = report.to_json()
        name = f"oracle-{channel}"
        (directory / f"{name}.json").write_text(dumps(value) + "\n", encoding="utf-8")
        (directory / f"{name}.html").write_text(render(report), encoding="utf-8")
        return Outcome(value, dict(checker.gap_hits), dict(checker.unmodeled))
    finally:
        driver.close()
        probes.close()


def summary(outcome: Outcome) -> dict[str, Any]:
    """Layer statuses and the first failures, small enough to read at a glance."""
    layers: dict[str, Counter[str]] = {}
    failures: list[str] = []
    for check in outcome.report["layers"]:  # type: ignore[union-attr]
        row = object_json(check)
        layers.setdefault(str(row["layer"]), Counter())[str(row["status"])] += 1
        if row["status"] == "fail":
            paths = row.get("diff")
            names = sorted(
                {
                    re.sub(r"/\d+", "", str(object_json(item)["path"]))
                    for item in (paths if isinstance(paths, list) else [])
                }
            )
            failures.append(f"{row['layer']} {row['note']}: {','.join(names)}")
    return {
        "verdict": outcome.report["verdict"],
        "first_failing_boundary": outcome.report["first_failing_boundary"],
        "layers": {name: dict(count) for name, count in sorted(layers.items())},
        "failures": sorted(Counter(failures).items()),
        "coverage_gaps": outcome.coverage_gaps,
        "unmodeled_input": outcome.unmodeled_input,
    }
