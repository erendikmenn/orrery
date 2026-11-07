"""Small exact project/thread aggregates from OpenAPI and data-model 7/9.

The live generator stays well below the 8,192-run quantile sampling boundary.
"""

from collections.abc import Callable
from decimal import Decimal
from typing import Literal
from urllib.parse import quote, urlencode

from orrery_oracle.model.canonical import Json
from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.merge import MergedRun
from orrery_oracle.model.offload import list_preview
from orrery_oracle.model.rollup import totals

from .drivers import Driver, object_json
from .normalize import iso, stored

Check = Callable[[int, Json, Json, str], None]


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
    return float(ordered[left] + (ordered[right] - ordered[left]) * (index - left))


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


def threads(
    runs: list[MergedRun], *, end_policy: Literal["max", "last_turn"] = "max"
) -> dict[str, dict[str, Json]]:
    result: dict[str, dict[str, Json]] = {}
    names = {
        str(run.values["thread_id"])
        for run in runs
        if run.derived["is_root"] and run.values.get("thread_id") is not None
    }
    for name in names:
        roots = sorted(
            [run for run in runs if run.derived["is_root"] and run.values.get("thread_id") == name],
            key=lambda run: (run.identity.start_us, run.identity.run_id.bytes),
        )
        trace_ids = {run.identity.trace_id for run in roots}
        aggregate = totals(run for run in runs if run.identity.trace_id in trace_ids)
        end = [
            int(str(run.values["end_time"]))
            for run in roots
            if run.values.get("end_time") is not None
        ]
        inputs, outputs = roots[0].values.get("inputs"), roots[-1].values.get("outputs")
        result[name] = {
            "thread_id": name,
            "project_id": str(roots[0].identity.project_id),
            "turn_count": len(roots),
            "error_count": sum(run.derived["status"] == "error" for run in roots),
            "first_start_time": roots[0].identity.start_us,
            "last_start_time": roots[-1].identity.start_us,
            "last_end_time": (max(end) if end else None)
            if end_policy == "max"
            else roots[-1].values.get("end_time"),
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
            check(10, expected, subset(observed, expected), "K3/D6 project totals")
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
                    check(10, exp, subset(bucket, exp), "K3/D6 bucket totals")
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
        expected_turns: list[Json] = [
            str(run.identity.run_id)
            for run in sorted(
                runs, key=lambda run: (run.identity.start_us, run.identity.run_id.bytes)
            )
            if run.derived["is_root"] and run.values.get("thread_id") == name
        ]
        check(10, expected_turns, observed_turns, "D5 thread turns")
