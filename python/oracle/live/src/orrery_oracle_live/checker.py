"""Wire -> archive -> raw events -> independent merge -> public reads.

Immediate post-ack reads are intentionally not retried: IO 7 promises visibility
at acknowledgement. A missing value is a boundary failure, not tolerated lag.
"""

import re
from collections import Counter
from dataclasses import replace
from pathlib import Path
from typing import cast
from uuid import UUID

from orrery_oracle.ledger import LedgerRecord, encode
from orrery_oracle.model.canonical import Json, dumps, loads
from orrery_oracle.model.events import Event
from orrery_oracle.model.ids import Segment, build_dotted_order, parse_dotted_order
from orrery_oracle.model.merge import MergedRun, MergePolicy, depth, merge_all
from orrery_oracle.model.offload import PAYLOAD_FIELDS, list_preview
from orrery_oracle.model.pricing import Price
from orrery_oracle.model.rollup import rollup, totals
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import LayerCheck, TraceReport, compare, diff

from .aggregates import check_aggregates
from .drivers import Answer, Driver, Request, object_json
from .metrics import counts
from .normalize import (
    JSON_FIELDS,
    SCALARS,
    Prediction,
    iso,
    normalize,
    reviewed_rules,
    stored,
)
from .policy import DEFAULT_POLICY, Policy
from .prices import priced
from .probes import Probes


def project(observed: dict[str, Json], expected: dict[str, Json]) -> dict[str, Json]:
    return {key: observed.get(key) for key in expected}


def search_fold(text: str) -> str:
    """Data-model 4.3: lowerUTF8 after replacing U+0130 with I and U+0131 with i.

    ClickHouse's lowerUTF8 lowers a final sigma to ς, as `str.lower` does.
    """
    return text.replace("\u0130", "I").replace("\u0131", "i").lower()


def search_tokens(text: str) -> set[str]:
    """Data-model 4.3: ASCII letters and digits and every non-ASCII scalar form tokens."""
    return set(re.findall(r"[0-9a-z\u0080-\U0010ffff]+", search_fold(text)))


def signature(check: LayerCheck) -> str:
    paths = sorted(
        {str(object_json(item)["path"]) for item in diff(check.expected, check.observed)}
    )
    # Different row positions are the same invariant; retain field names.
    fields = sorted(
        {"/".join(piece for piece in path.split("/") if not piece.isdigit()) for path in paths}
    )
    return f"L{check.layer}:{check.note}:" + ",".join(fields)


class Checker:
    def __init__(
        self,
        driver: Driver,
        probes: Probes,
        directory: Path,
        seed: str,
        policy: Policy = DEFAULT_POLICY,
        revision: str = "unspecified",
    ) -> None:
        self.driver, self.probes, self.directory, self.seed = (
            driver,
            probes,
            directory,
            seed,
        )
        self.policy = policy
        self.revision = revision
        self.merge_policy = MergePolicy(has_start=policy.has_start)
        self.predictions: list[Prediction] = []
        self.checks: list[LayerCheck] = []
        self.previous_seq: int | None = None
        self.steps = 0
        self.plan: list[Json] = []
        self.failures: dict[str, list[Json]] = {}
        # Price rows in force (data-model 9): the lockstep fills it; empty prices nothing.
        self.prices: list[Price] = []
        # The IO 10.3 corners each exchange reached, from the model's own state.
        self.corners: Counter[str] = Counter()

    def check(self, layer: int, expected: Json, observed: Json, note: str) -> None:
        self.checks.append(compare(layer, expected, observed, note=note))

    def exchange(self, request: Request, workspace: str) -> set[str]:
        self.steps += 1
        self.checks = [LayerCheck(0, "pass", note="L0 wire decoded by independent driver")]
        ops = request.operations()
        duplicate: list[bool] = []
        known_starts = {
            (str(p.event.identity.workspace_id), str(p.event.identity.run_id))
            for p in self.predictions
            if p.event.kind == "start" and p.event.source == "langsmith"
        }
        for op in ops:
            key = (workspace, str(op.fields.get("id")))
            duplicate.append(op.kind == "post" and key in known_starts)
            if op.kind == "post":
                known_starts.add(key)
        before_counts = counts(self.driver)
        answer = self.driver.send(request, workspace)
        after_counts = counts(self.driver)
        expected_counts: dict[str, Json] = {
            "accepted": len(ops) - sum(duplicate),
            "duplicate": sum(duplicate),
            "rejected": 0,
        }
        delta_counts: dict[str, Json] = {
            key: value - before_counts.get(key, 0) for key, value in after_counts.items()
        }
        self.check(13, expected_counts, delta_counts, "C5 operation metrics")
        expected_status = (
            200
            if request.protocol.startswith("otlp")
            else (409 if request.protocol == "langsmith-run" and duplicate[0] else 202)
        )
        self.check(1, expected_status, answer.status, "C1 response status")
        if expected_status in (200, 202):
            # OTLP protobuf success is the empty protobuf message, represented as None.
            self.check(
                1,
                None if request.protocol == "otlp-http-protobuf" else {},
                answer.body,
                "L1 success body",
            )
        try:
            archived = self.probes.archive(workspace, request.body)
            envelope = archived.envelope
            envelope.validate_observation(
                answer.sent_us, answer.acked_us, previous_seq_end=self.previous_seq
            )
            self.previous_seq = envelope.seq_base + envelope.seq_count - 1
            self.check(
                2,
                {
                    "protocol": request.protocol,
                    "path": request.path,
                    "count": len(ops),
                    "mapping_rules": reviewed_rules(request.protocol),
                    "encoding": request.headers.get("content-encoding"),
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
        except (ValueError, OSError) as error:
            self.check(
                2,
                "one valid matching archive and envelope",
                str(error),
                "C1/C2/O9 archive",
            )
            return self.finish(answer, workspace)
        if envelope.mapping_rules != reviewed_rules(request.protocol):
            return self.finish(answer, workspace)
        touched: set[tuple[str, str]] = set()
        for index, op in enumerate(ops):
            prediction = priced(
                normalize(op, envelope, index, error_encoding=self.policy.error_encoding),
                self.prices,
            )
            touched.add((workspace, str(prediction.event.identity.trace_id)))
            self.corner(prediction, duplicate[index], request.protocol)
            if not duplicate[index]:
                self.predictions.append(prediction)
        expected_request: list[Json] = sorted(
            [
                {
                    "event_id": str(p.event.event_id),
                    "workspace_id": workspace,
                    "seq": p.event.seq,
                }
                for p in self.predictions
                if p.event.request_id == envelope.request_id
            ],
            key=lambda row: str(object_json(row)["event_id"]),
        )
        observed_request: list[Json] = list(
            self.probes.clickhouse("request", request=str(envelope.request_id))
        )
        self.check(
            3,
            expected_request,
            sorted(observed_request, key=lambda row: str(object_json(row)["event_id"])),
            "C3/C4/T2 request rows",
        )
        for ws, trace in sorted(touched):
            self.trace(ws, trace)
        return self.finish(answer, workspace)

    def corner(self, prediction: Prediction, duplicate: bool, protocol: str) -> None:
        """Count the IO 10.3 corner an operation reaches, from the predictions so far."""
        event = prediction.event
        corners = self.corners
        if duplicate:
            corners["dup-create-409" if protocol == "langsmith-run" else "dup-create-dropped"] += 1
            return
        same = [p.event for p in self.predictions if p.event.identity == event.identity]
        ends = [e for e in same if e.kind == "end"]
        if event.kind == "end" and not any(e.kind == "start" for e in same) and not ends:
            corners["end-before-start"] += 1
        if event.kind == "update" and ends:
            corners["update-after-end"] += 1
        if event.kind == "end" and ends:
            end = event.values.get("end_time")
            last = ends[-1].values.get("end_time")
            if isinstance(end, int) and isinstance(last, int) and end != last:
                corners["second-end-" + ("earlier" if end < last else "later")] += 1
        if event.event_us == event.received_us + 300_000_000:
            corners["clamp-active"] += 1
        if any(e.event_us == event.event_us and e.kind != event.kind for e in same):
            corners["tie-by-phase"] += 1
        if any(
            e.event_us == event.event_us and e.kind == event.kind and e.values != event.values
            for e in same
        ):
            corners["tie-by-seq"] += 1
        parent = event.values.get("parent_run_id")
        if isinstance(parent, str) and not any(
            str(p.event.identity.run_id) == parent for p in self.predictions
        ):
            corners["orphan-child"] += 1
        for field, payload in prediction.payloads.items():
            if payload.pointer:
                corners["offloaded-" + field] += 1
            text = payload.full_bytes
            if b"\\u0000" in text:
                corners["nul"] += 1
            if b"\\ud800" in text or b"\xef\xbf\xbd" in text:
                corners["lone-surrogate"] += 1
        if any(event.values.get(name) is not None for name in ("prompt_cost", "total_cost")):
            corners["costed"] += 1

    def finish(self, answer: Answer, workspace: str, suffix: str = "") -> set[str]:
        failures = {signature(check) for check in self.checks if check.status == "fail"}
        for key in failures:
            self.failures.setdefault(key, list(self.plan))
        # Every observation is joined to its exchange; reports are emitted for every failing step.
        with self.driver.ledger.open("a") as ledger:
            ledger.write(
                encode(
                    LedgerRecord(
                        "observation",
                        answer.req,
                        1,
                        {
                            "layer": f"L{check.layer}",
                            "status": check.status,
                            "note": check.note,
                        },
                    )
                    for check in self.checks
                )
            )
        if failures:
            self.directory.mkdir(parents=True, exist_ok=True)
            path = self.directory / f"step-{self.steps}{suffix}"
            report = TraceReport(
                self.driver.scenario,
                "Live tracing lockstep",
                list(self.plan),
                tuple(self.checks),
                f"uv run --project python/oracle/live orrery-oracle-live replay {path}.plan.json "
                f"--has-start {self.policy.has_start} "
                f"--missing-parent-time {self.policy.missing_parent_time} "
                f"--error-encoding {self.policy.error_encoding} "
                f"--endpoint {str(self.driver.client.base_url).rstrip('/')}",
                str(self.driver.ledger),
                workspace_id=workspace,
                seed=self.seed,
                lane="T5-local",
                commit=self.revision,
                spec_refs=(
                    "data-model.md#53-the-rule",
                    "data-model.md#84-raw-event-archive",
                    "langsmith-compat.md#91-token-and-cost-rollups",
                ),
                policies={
                    "canonical": "canonical JSON with exact tokens (G1); OTLP numbers by binary64 "
                    "value (ADR 0036); sorted model bytes for offload",
                    "error_encoding": self.policy.error_encoding,
                    "missing_parent_time": self.policy.missing_parent_time,
                    "has_start": self.policy.has_start,
                    "read_window_ms": 0,
                },
            )
            path.with_suffix(".json").write_text(dumps(report.to_json()) + "\n")
            path.with_suffix(".html").write_text(render(report))
            Path(str(path) + ".plan.json").write_text(dumps(list(self.plan)) + "\n")
        return failures

    def trace(self, workspace: str, trace: str) -> None:
        predictions = [
            p
            for p in self.predictions
            if str(p.event.identity.workspace_id) == workspace
            and str(p.event.identity.trace_id) == trace
        ]
        actual_rows = [
            stored(row)
            for row in self.probes.clickhouse("events", workspace=workspace, trace=trace)
        ]
        expected_rows = [stored(p.row()) for p in predictions]

        def key(row: Json) -> str:
            return str(object_json(row)["event_id"])

        self.check(
            3,
            sorted(expected_rows, key=key),
            sorted(actual_rows, key=key),
            "C3/C4 raw event conservation",
        )
        for p in predictions:
            for field, payload in p.payloads.items():
                if payload.pointer:
                    try:
                        actual = self.probes.blob(str(payload.pointer))
                        # Digest equality is exact even when JSON spelling is a G1 gap.
                        self.check(
                            4,
                            payload.full_bytes.decode(),
                            actual.decode(),
                            "C7 blob " + field,
                        )
                    except (ValueError, OSError) as error:
                        self.check(4, "valid predicted blob", str(error), "C7 blob " + field)
        merged = list(merge_all((p.event for p in predictions), self.merge_policy).values())
        # Independently merge observed raw values too; retain product event key observations.
        observed_events: list[Event] = []
        by_event = {str(p.event.event_id): p.event for p in predictions}
        for row in actual_rows:
            original = by_event.get(str(row["event_id"]))
            if original is not None:
                values = {field: value for field, value in row.items() if field in original.values}
                observed_events.append(
                    replace(
                        original,
                        values=values,
                        seq=int(str(row["seq"])),
                        event_us=int(str(row["event_time"])),
                        received_us=int(str(row["received_at"])),
                    )
                )
        observed_merge = merge_all(observed_events, self.merge_policy)
        views = {
            name: {
                str(row["run_id"]): stored(row)
                for row in self.probes.clickhouse(name, workspace=workspace, trace=trace)
            }
            for name in ("trace", "list")
        }
        for run in merged:
            rid = str(run.identity.run_id)
            own: dict[str, Json] = {**run.values, **run.derived}
            own.pop("depth", None)
            own.pop("metadata_set", None)
            own.pop("tags_set", None)
            other = observed_merge.get(run.identity)
            observed = {**other.values, **other.derived} if other else {}
            self.check(5, own, project(observed, own), "V1 model merge of stored rows")
            self.check(5, own, project(views["trace"].get(rid, {}), own), "V1 trace_runs")
            list_expected = {
                key: value
                for key, value in own.items()
                if key
                not in {
                    *PAYLOAD_FIELDS,
                    *(key + "_ref" for key in PAYLOAD_FIELDS),
                    *JSON_FIELDS,
                }
            }
            for field in ("inputs", "outputs", "error"):
                value = own.get(field)
                list_expected[field + "_preview"] = (
                    list_preview(value) if isinstance(value, str) else None
                )
            self.check(
                5,
                list_expected,
                project(views["list"].get(rid, {}), list_expected),
                "V1 runs_merged",
            )
            self.reads(run, merged, predictions)
        self.tree(workspace, trace, merged)

    def reads(self, run: MergedRun, trace: list[MergedRun], predictions: list[Prediction]) -> None:
        identity, values = run.identity, run.values
        ws, rid = str(identity.workspace_id), str(identity.run_id)
        dotted = values.get("dotted_order") or self.dotted(run, trace)
        expected: dict[str, Json] = {
            key: values.get(key) for key in (*SCALARS, "end_time", "first_token_time")
        }
        expected.update(
            {
                "id": rid,
                "trace_id": str(identity.trace_id),
                "start_time": identity.start_us,
                "tags": values.get("tags", []),
                "dotted_order": dotted,
                "status": run.derived["status"],
                **rollup(run, trace),
            }
        )
        expected.pop("thread_id", None)
        expected.pop("model", None)
        expected.pop("provider", None)
        native_expected = {
            **expected,
            "project_id": str(identity.project_id),
            "dotted_order": values.get("dotted_order"),
            "metadata": values.get("metadata", {}),
            **{
                key: run.derived[key]
                for key in (
                    "event_count",
                    "latency_ms",
                    "is_root",
                    "last_event_time",
                    "last_received_at",
                )
            },
        }
        ls_expected: dict[str, Json] = {
            **expected,
            "session_id": str(identity.project_id),
            "name": values.get("name", ""),
            "run_type": values.get("run_type", "chain"),
            "parent_run_ids": [str(part.run_id) for part in parse_dotted_order(str(dotted))[:-1]],
        }
        winner = {str(p.event.event_id): p for p in predictions}
        for field in PAYLOAD_FIELDS:
            event_id = run.winners.get(field)
            payload = winner[str(event_id)].payloads[field] if event_id else None
            if payload:
                full = (
                    payload.full_bytes.decode()
                    if field == "error" and self.policy.error_encoding == "raw"
                    else loads(payload.full_bytes)
                )
                ls_expected[field] = full
                native_expected[field] = (
                    {
                        "offloaded": True,
                        "preview": payload.text,
                        "size_bytes": len(payload.full_bytes),
                    }
                    if payload.pointer
                    else {"offloaded": False, "value": full}
                )
                if payload.pointer:
                    answer = self.driver.api("GET", f"/api/v1/runs/{rid}/payloads/{field}", ws)
                    self.check(
                        6,
                        {"status": 200, "body": full},
                        {"status": answer.status, "body": answer.body},
                        "C7 full payload read " + field,
                    )
            else:
                ls_expected[field] = {} if field == "inputs" else None
        for native, exp in ((True, native_expected), (False, ls_expected)):
            answer = self.driver.detail(ws, rid, native=native)
            body = stored(object_json(answer.body)) if answer.status == 200 else {}
            self.check(
                6 if native else 7,
                {"status": 200, **exp},
                {"status": answer.status, **project(body, exp)},
                "V1/D2 detail",
            )

    def dotted(self, run: MergedRun, trace: list[MergedRun]) -> str:
        if isinstance(run.values.get("dotted_order"), str):
            return str(run.values["dotted_order"])
        parts = [Segment(run.identity.start_us, run.identity.run_id)]
        parent = run.values.get("parent_run_id")
        by_id = {str(row.identity.run_id): row for row in trace}
        while isinstance(parent, str):
            ancestor = by_id.get(parent)
            if ancestor is None:
                # Explicit gap policy: a missing parent uses its earliest direct child.
                start = min(
                    row.identity.start_us
                    for row in trace
                    if row.values.get("parent_run_id") == parent
                )
                if self.policy.missing_parent_time == "current_child":
                    start = run.identity.start_us
                parts.append(Segment(start, UUID(parent)))
                break
            parts.append(Segment(ancestor.identity.start_us, ancestor.identity.run_id))
            parent = ancestor.values.get("parent_run_id")
        return build_dotted_order(tuple(reversed(parts)))

    def tree(self, workspace: str, trace_id: str, runs: list[MergedRun]) -> None:
        answer = self.driver.tree(workspace, trace_id)
        body = object_json(answer.body) if answer.status == 200 else {}
        expected: dict[str, Json] = {
            "run_count": len(runs),
            "trace_id": trace_id,
            **{
                key: value
                for key, value in totals(runs).items()
                if key in ("total_tokens", "total_cost")
            },
        }
        self.check(8, expected, project(body, expected), "K2 trace totals")
        items = body.get("runs", [])
        observed = (
            {str(object_json(item)["id"]): object_json(item) for item in items}
            if isinstance(items, list)
            else {}
        )
        expected_ids = {str(run.identity.run_id) for run in runs}
        for run in runs:
            dotted = self.dotted(run, runs)
            ancestors = parse_dotted_order(dotted)[:-1]
            expected_ids.update(str(part.run_id) for part in ancestors)
            exp: dict[str, Json] = {
                "id": str(run.identity.run_id),
                "depth": depth(run, runs),
                "placeholder": False,
                "dotted_order": dotted,
                "parent_run_id": run.values.get("parent_run_id"),
                "status": run.derived["status"],
            }
            self.check(
                8,
                exp,
                project(observed.get(str(run.identity.run_id), {}), exp),
                "D1 trace node",
            )
        self.check(
            8,
            cast(Json, sorted(expected_ids)),
            cast(Json, sorted(observed)),
            "D1 placeholders",
        )
        order: list[Json] = (
            [object_json(item).get("dotted_order") for item in items]
            if isinstance(items, list)
            else []
        )
        self.check(8, sorted(order, key=str), order, "D1 tree order")

    def sweep(
        self, workspaces: list[str], projects: list[str], traces: list[str], anchor: int
    ) -> None:
        """Workspace routing T1/T3 and query completeness for all planned trace IDs."""
        self.checks = []
        for workspace_index, workspace in enumerate(workspaces):
            for trace in traces:
                runs = list(
                    merge_all(
                        p.event
                        for p in self.predictions
                        if str(p.event.identity.workspace_id) == workspace
                        and str(p.event.identity.trace_id) == trace
                    ).values()
                )
                expected = sorted(str(run.identity.run_id) for run in runs)
                answer = self.driver.query(workspace, {"trace": trace, "limit": 100}, native=False)
                body = object_json(answer.body) if answer.status == 200 else {}
                items = body.get("runs", [])
                actual = (
                    sorted(str(object_json(item)["id"]) for item in items)
                    if isinstance(items, list)
                    else []
                )
                self.check(
                    9,
                    cast(Json, expected),
                    cast(Json, actual),
                    "D3/T1 workspace query completeness",
                )
                query: dict[str, Json] = {
                    "project_ids": [projects[workspace_index]],
                    "time_range": {"from": iso(anchor - 1), "to": iso(anchor + 10)},
                    "filter": {"op": "eq", "field": "trace_id", "value": trace},
                    "sort": {"field": "start_time", "direction": "desc"},
                    "limit": 1,
                }
                ordered: list[Json] = [
                    str(run.identity.run_id)
                    for run in sorted(
                        runs,
                        key=lambda run: (
                            run.identity.start_us,
                            run.identity.run_id.bytes,
                        ),
                        reverse=True,
                    )
                ]
                # Full paging plus three deterministic model filters; no unbounded cursor loop.
                for mode in ("all", "roots", "pending", "search"):
                    filtered = list(runs)
                    q = dict(query)
                    if mode == "roots":
                        q["root_only"] = True
                        filtered = [run for run in filtered if run.derived["is_root"]]
                    elif mode == "pending":
                        q["filter"] = {
                            "op": "and",
                            "filters": [
                                query["filter"],
                                {"op": "eq", "field": "status", "value": "pending"},
                            ],
                        }
                        filtered = [run for run in filtered if run.derived["status"] == "pending"]
                    elif mode == "search":
                        q["search"] = "plain"
                        matches = {
                            p.event.identity
                            for p in self.predictions
                            if any(
                                field in ("inputs", "outputs", "error")
                                and "plain" in search_tokens(payload.text)
                                for field, payload in p.payloads.items()
                            )
                        }
                        filtered = [run for run in filtered if run.identity in matches]
                    wanted = {str(run.identity.run_id) for run in filtered}
                    found: list[Json] = []
                    cursors: set[str] = set()
                    for _ in range(len(runs) + 2):
                        answer = self.driver.query(workspace, q, native=True)
                        self.check(9, 200, answer.status, "D3 native query status")
                        page = object_json(answer.body) if answer.status == 200 else {}
                        page_items = page.get("items", [])
                        if isinstance(page_items, list):
                            found.extend(object_json(item).get("id") for item in page_items)
                        cursor = page.get("next_cursor")
                        if not isinstance(cursor, str) or cursor in cursors:
                            break
                        cursors.add(cursor)
                        q["cursor"] = cursor
                    self.check(
                        9,
                        [rid for rid in ordered if rid in wanted],
                        found,
                        "D3/D4/T1 native query " + mode,
                    )
        for index, workspace in enumerate(workspaces):
            runs = list(
                merge_all(
                    (
                        p.event
                        for p in self.predictions
                        if str(p.event.identity.workspace_id) == workspace
                    ),
                    self.merge_policy,
                ).values()
            )
            check_aggregates(self.driver, self.check, workspace, projects[index], runs, anchor)
        # Use the last answer as the observation join; report sweeps even at teardown.
        self.finish(answer, workspace, "-sweep")
