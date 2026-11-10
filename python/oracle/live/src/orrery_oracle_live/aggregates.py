"""Small exact project/thread aggregates from OpenAPI and data-model 7/9.

The live generator stays well below the 8,192-run quantile sampling boundary.
"""

from collections.abc import Callable
from decimal import ROUND_FLOOR, ROUND_HALF_UP, Decimal
from typing import Any, Literal
from urllib.parse import quote, urlencode
from uuid import UUID

from orrery_oracle.model.canonical import Json
from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.merge import MergedRun, has_root, head_of, trace_thread
from orrery_oracle.model.offload import list_preview
from orrery_oracle.model.rollup import totals, trace_summary

from .drivers import Driver, object_json
from .normalize import iso, stored

Check = Callable[[int, Json, Json, str], None]


MICROSECOND = Decimal("0.001")


class Quantile(float):
    """A quantile as the model predicts it: the exact R-7 value rounded to 1 us.

    Data-model 13: "any engine ... may differ from the exact value by at most 1 us, and
    only where the exact value is a rounding tie or within the binary64 error of one."
    `error` is that binary64 error in ms; `answers` are the values the sentence allows:
    the rounded value and, at or within `error` of a tie, its other neighbour.
    """

    answers: frozenset[float]

    def __new__(cls, exact: Decimal, error: Decimal = Decimal(0)) -> "Quantile":
        rounded = exact.quantize(MICROSECOND, rounding=ROUND_HALF_UP)
        self = super().__new__(cls, float(rounded))
        fraction = (exact / MICROSECOND) % 1
        if abs(fraction - Decimal("0.5")) * MICROSECOND <= error:
            below = exact.quantize(MICROSECOND, rounding=ROUND_FLOOR)
            above = below + MICROSECOND
            self.answers = frozenset({float(rounded), float(below), float(above)})
        else:
            self.answers = frozenset({float(rounded)})
        return self


def binary64_error(n: int, left: Decimal, right: Decimal) -> Decimal:
    """The data-model 13 bound on the binary64 error of interpolating `left` and `right`."""
    return (Decimal(2) ** -52) * (n * abs(right - left) + 4 * (abs(left) + abs(right)))


def quantile(values: list[Decimal], fraction: Decimal) -> Json:
    """OpenAPI StatsBucket: R-7 linear interpolation, exact for small samples."""
    if len(values) > 8192:
        raise ValueError("quantile sampling above 8192 is outside this live subset")
    if not values:
        return None
    ordered = sorted(values)
    index = (len(ordered) - 1) * fraction
    left = int(index)
    right = min(left + 1, len(ordered) - 1)
    return Quantile(
        ordered[left] + (ordered[right] - ordered[left]) * (index - left),
        binary64_error(len(ordered), ordered[left], ordered[right]),
    )


def within_contract(expected: dict[str, Any], observed: dict[str, Json]) -> dict[str, Json]:
    """`observed`, with a quantile the data-model 13 rounding sentence allows set to its
    predicted value: no other answer compares equal."""
    result = dict(observed)
    for name, value in expected.items():
        if isinstance(value, Quantile) and result.get(name) in value.answers:
            result[name] = float(value)
    return result


def stats(
    runs: list[MergedRun], *, root_only: bool, empty_error_rate: Json = None
) -> dict[str, Json]:
    counted = [run for run in runs if not root_only or run.derived["is_root"]]
    errors = sum(run.derived["status"] == "error" for run in counted)
    latency = [
        Decimal(str(run.derived["latency_ms"]))
        for run in counted
        if run.derived["latency_ms"] is not None
    ]
    first_token = [
        Decimal(int(str(run.values["first_token_time"])) - run.identity.start_us) / 1000
        for run in counted
        if run.values.get("first_token_time") is not None
    ]
    aggregate = totals(runs)
    for field in ("prompt_tokens", "completion_tokens", "total_tokens"):
        aggregate[field] = aggregate[field] or 0
    return {
        "run_count": len(counted),
        "error_count": errors,
        "error_rate": errors / len(counted) if counted else empty_error_rate,
        "latency_p50_ms": quantile(latency, Decimal("0.5")),
        "latency_p99_ms": quantile(latency, Decimal("0.99")),
        "first_token_p50_ms": quantile(first_token, Decimal("0.5")),
        **aggregate,
    }


def by_trace(runs: list[MergedRun]) -> dict[UUID, list[MergedRun]]:
    """Whole traces: every project and start time of the workspace."""
    traces: dict[UUID, list[MergedRun]] = {}
    for run in runs:
        traces.setdefault(run.identity.trace_id, []).append(run)
    return traces


def rootless_counts(runs: list[MergedRun]) -> dict[int, tuple[int, int]]:
    """Per head start, the rootless traces there and those holding an error run."""
    counts: dict[int, tuple[int, int]] = {}
    for trace in by_trace(runs).values():
        head = head_of(trace)
        if head is None or has_root(trace):
            continue
        failed = any(run.derived["status"] == "error" for run in trace)
        total, errors = counts.get(head.identity.start_us, (0, 0))
        counts[head.identity.start_us] = (total + 1, errors + int(failed))
    return counts


def rootless_turns(runs: list[MergedRun]) -> dict[str, list[tuple[MergedRun, list[MergedRun]]]]:
    """Per thread, the head and the whole trace of each rootless turn."""
    turns: dict[str, list[tuple[MergedRun, list[MergedRun]]]] = {}
    for trace in by_trace(runs).values():
        head = head_of(trace)
        thread = trace_thread(trace)
        if head is not None and thread is not None and not has_root(trace):
            turns.setdefault(thread, []).append((head, trace))
    return turns


def turn_order(run: MergedRun) -> tuple[int, bytes]:
    return (run.identity.start_us, run.identity.run_id.bytes)


def threads(
    runs: list[MergedRun], *, end_policy: Literal["max", "last_turn"] = "max"
) -> dict[str, dict[str, Json]]:
    result: dict[str, dict[str, Json]] = {}
    rootless = rootless_turns(runs)
    names = set(rootless) | {
        str(run.values["thread_id"])
        for run in runs
        if run.derived["is_root"] and run.values.get("thread_id") is not None
    }
    for name in names:
        roots = sorted(
            [run for run in runs if run.derived["is_root"] and run.values.get("thread_id") == name],
            key=turn_order,
        )
        turns = rootless.get(name, [])
        heads = sorted((head for head, _ in turns), key=turn_order)
        every = sorted([*roots, *heads], key=turn_order)
        trace_ids = {run.identity.trace_id for run in every}
        aggregate = totals(run for run in runs if run.identity.trace_id in trace_ids)
        end = [
            int(str(run.values["end_time"]))
            for run in roots
            if run.values.get("end_time") is not None
        ]
        inputs = roots[0].values.get("inputs") if roots else None
        outputs = roots[-1].values.get("outputs") if roots else None
        last_root_end = roots[-1].values.get("end_time") if roots else None
        result[name] = {
            "thread_id": name,
            "project_id": str(every[0].identity.project_id),
            "turn_count": len(every),
            "rootless_turn_count": len(heads),
            "error_count": sum(run.derived["status"] == "error" for run in roots),
            "rootless_error_turn_count": sum(
                any(run.derived["status"] == "error" for run in trace) for _, trace in turns
            ),
            "first_start_time": every[0].identity.start_us,
            "last_start_time": every[-1].identity.start_us,
            "last_end_time": (max(end) if end else None) if end_policy == "max" else last_root_end,
            "first_inputs_preview": list_preview(inputs) if isinstance(inputs, str) else None,
            "last_outputs_preview": list_preview(outputs) if isinstance(outputs, str) else None,
            "total_tokens": aggregate["total_tokens"],
            "total_cost": aggregate["total_cost"],
        }
    return result


def subset(value: dict[str, Json], expected: dict[str, Json]) -> dict[str, Json]:
    result = {key: value.get(key) for key in expected}
    for field in ("first_start_time", "last_start_time", "last_end_time"):
        if isinstance(result.get(field), str):
            result[field] = timestamp_us(str(result[field]))
    for field in ("first_inputs_preview", "last_outputs_preview"):
        if field in result:
            result[field] = stored({"inputs_preview": result[field]})["inputs_preview"]
    return result


def summary_subset(value: dict[str, Json], expected: dict[str, Json]) -> dict[str, Json]:
    """The observed trace facts in the model's units."""
    result = {key: value.get(key) for key in expected}
    for field in ("start_time", "end_time", "first_token_time", "last_received_at"):
        if isinstance(result.get(field), str):
            result[field] = timestamp_us(str(result[field]))
    return result


def check_traces(
    driver: Driver,
    check: Check,
    workspace: str,
    project: str,
    runs: list[MergedRun],
    time_range: dict[str, Json],
) -> None:
    """RL-015: one summary per trace, and a rootless trace's outcome stays unknown."""
    observed: dict[str, dict[str, Json]] = {}
    body: dict[str, Json] = {"project_ids": [project], "time_range": time_range, "limit": 200}
    while True:
        answer = driver.api("POST", "/api/v1/traces/query", workspace, body)
        check(10, 200, answer.status, "RL-015 traces query status")
        page = object_json(answer.body) if answer.status == 200 else {}
        items = page.get("items", [])
        if isinstance(items, list):
            rows = [object_json(item) for item in items]
            observed.update({str(row["trace_id"]): row for row in rows})
        cursor = page.get("next_cursor")
        if not isinstance(cursor, str):
            break
        body["cursor"] = cursor
    # A generated trace gets its events now, so only a root moves its state.
    now = max((int(str(run.derived["last_received_at"])) for run in runs), default=0)
    expected = {str(trace): trace_summary(rows, now) for trace, rows in by_trace(runs).items()}
    expected_traces: list[Json] = [*sorted(expected)]
    observed_traces: list[Json] = [*sorted(observed)]
    check(10, expected_traces, observed_traces, "RL-015 trace membership")
    for trace, exp in expected.items():
        check(10, exp, summary_subset(observed.get(trace, {}), exp), "RL-015 trace summary")


def check_aggregates(
    driver: Driver,
    check: Check,
    workspace: str,
    project: str,
    runs: list[MergedRun],
    anchor: int,
    *,
    bucket_origin_us: int = 0,
) -> None:
    time_range: dict[str, Json] = {"from": iso(anchor - 1), "to": iso(anchor + 10)}
    rootless = rootless_counts(runs)
    check_traces(driver, check, workspace, project, runs, time_range)
    for interval, width in (("1m", 60_000_000), ("1h", 3_600_000_000)):
        for root_only in (True, False):
            query = urlencode(
                {**time_range, "interval": interval, "root_only": str(root_only).lower()}
            )
            answer = driver.api("GET", f"/api/v1/projects/{project}/stats?{query}", workspace)
            check(10, 200, answer.status, "D6 stats status")
            body = object_json(answer.body) if answer.status == 200 else {}
            expected = stats(runs, root_only=root_only)
            observed = object_json(body.get("totals", {}))
            check(
                10,
                expected,
                within_contract(expected, subset(observed, expected)),
                "K3/D6 project totals",
            )
            check(
                10,
                [sum(c[0] for c in rootless.values()), sum(c[1] for c in rootless.values())],
                [observed.get("rootless_trace_count"), observed.get("rootless_error_trace_count")],
                "RL-015 rootless totals",
            )
            buckets = body.get("buckets", [])
            seen: set[int] = set()
            if isinstance(buckets, list):
                for value in buckets:
                    bucket = object_json(value)
                    start = timestamp_us(str(bucket["start"]))
                    seen.add(start)
                    check(10, 0, (start - bucket_origin_us) % width, "D6 UTC bucket alignment")
                    members = [
                        run for run in runs if start <= run.identity.start_us < start + width
                    ]
                    exp = stats(members, root_only=root_only)
                    check(
                        10,
                        exp,
                        within_contract(exp, subset(bucket, exp)),
                        "K3/D6 bucket totals",
                    )
                    here = [c for at, c in rootless.items() if start <= at < start + width]
                    check(
                        10,
                        [sum(c[0] for c in here), sum(c[1] for c in here)],
                        [
                            bucket.get("rootless_trace_count"),
                            bucket.get("rootless_error_trace_count"),
                        ],
                        "RL-015 rootless bucket",
                    )
            first = (anchor - 1 - bucket_origin_us) // width * width + bucket_origin_us
            last = (anchor + 9 - bucket_origin_us) // width * width + bucket_origin_us
            check(
                10,
                set(range(first, last + width, width)) == seen,
                True,
                "D6 dense buckets intersecting the requested range",
            )
    answer = driver.api(
        "POST",
        f"/api/v1/projects/{project}/threads/query",
        workspace,
        {"time_range": time_range, "limit": 100},
    )
    check(10, 200, answer.status, "D5 threads query status")
    body = object_json(answer.body) if answer.status == 200 else {}
    rows = body.get("items", [])
    expected_threads = threads(runs)
    observed_threads = (
        {str(object_json(row)["thread_id"]): object_json(row) for row in rows}
        if isinstance(rows, list)
        else {}
    )
    check(
        10, list(sorted(expected_threads)), list(sorted(observed_threads)), "D5 thread membership"
    )
    for name, exp in expected_threads.items():
        check(10, exp, subset(observed_threads.get(name, {}), exp), "K3/D5 thread summary")
        answer = driver.api(
            "GET", f"/api/v1/projects/{project}/threads/{quote(name, safe='')}", workspace
        )
        check(10, 200, answer.status, "D5 thread detail status")
        detail = object_json(answer.body) if answer.status == 200 else {}
        check(10, exp, subset(object_json(detail.get("thread", {})), exp), "K3/D5 thread detail")
        turns = detail.get("turns", [])
        observed_turns: list[Json] = (
            [object_json(turn).get("id") for turn in turns] if isinstance(turns, list) else []
        )
        heads = [head for head, _ in rootless_turns(runs).get(name, [])]
        expected_turns: list[Json] = [
            str(run.identity.run_id)
            for run in sorted(
                [
                    *(
                        run
                        for run in runs
                        if run.derived["is_root"] and run.values.get("thread_id") == name
                    ),
                    *heads,
                ],
                key=turn_order,
            )
        ]
        check(10, expected_turns, observed_turns, "D5 thread turns")
