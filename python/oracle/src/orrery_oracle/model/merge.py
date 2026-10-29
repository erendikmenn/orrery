"""Field-level LWW, independent of database aggregation implementations."""

from collections.abc import Iterable
from dataclasses import dataclass
from typing import Literal
from uuid import UUID

from .canonical import Json, dumps
from .events import Event, Identity, MergeKey
from .ids import parse_dotted_order
from .offload import PAYLOAD_FIELDS


@dataclass(frozen=True)
class MergePolicy:
    """Spec: data-model.md#55-derived-fields"""

    has_start: Literal["langsmith", "all_starts"] = "all_starts"
    event_count: Literal["rows", "distinct_ids"] = "rows"


DEFAULT_POLICY = MergePolicy()


@dataclass(frozen=True)
class MergedRun:
    """Winners preserve an explanation of every chosen field, including pointer clears.

    Spec: data-model.md#53-the-rule
    """

    identity: Identity
    values: dict[str, Json]
    derived: dict[str, Json]
    winners: dict[str, UUID]


def merge(events: Iterable[Event], policy: MergePolicy = DEFAULT_POLICY) -> MergedRun:
    """Merge one identity's event multiset; identities never silently combine.

    Spec: data-model.md#53-the-rule
    Spec: data-model.md#54-consequences
    Spec: data-model.md#55-derived-fields
    """
    rows = list(events)
    if not rows:
        raise ValueError("cannot merge an empty event set")
    identity = rows[0].identity
    seen: dict[UUID, Event] = {}
    keys: dict[str, MergeKey] = {}
    values: dict[str, Json] = {}
    winners: dict[str, UUID] = {}
    for event in rows:
        if event.identity != identity:
            raise ValueError("cannot merge conflicting identities")
        previous = seen.get(event.event_id)
        if previous is not None and (
            (previous.key, previous.received_us, previous.source, previous.request_id)
            != (event.key, event.received_us, event.source, event.request_id)
            or dumps(dict(previous.values)) != dumps(dict(event.values))
        ):
            raise ValueError("event_id must identify immutable content")
        seen[event.event_id] = event
        for field, value in event.values.items():
            if field.endswith(("_ref", "_set")) or value is None:
                continue
            if field in {"tags", "metadata"} and event.values.get(field + "_set") == 0:
                continue
            if field not in keys or event.key > keys[field]:
                values[field], keys[field], winners[field] = value, event.key, event.event_id
                if field in PAYLOAD_FIELDS:
                    values[field + "_ref"] = event.values.get(field + "_ref")
                    winners[field + "_ref"] = event.event_id
    heartbeat = [row for row in rows if row.kind == "heartbeat"]
    end = values.get("end_time")
    latency: float | None = None
    if isinstance(end, int):
        latency = max(0, end - identity.start_us) / 1000
    derived: dict[str, Json] = {
        "status": "error"
        if values.get("error") is not None
        else "success"
        if end is not None
        else "pending",
        "is_root": values.get("parent_run_id") is None,
        "latency_ms": latency,
        "has_start": any(
            row.kind == "start" and (row.source == "langsmith" or policy.has_start == "all_starts")
            for row in rows
        ),
        "event_count": len(rows) if policy.event_count == "rows" else len(seen),
        "first_event_time": min(row.event_us for row in rows),
        "last_event_time": max(row.event_us for row in rows),
        "first_received_at": min(row.received_us for row in rows),
        "last_received_at": max(row.received_us for row in rows),
        "last_heartbeat_at": max((row.event_us for row in heartbeat), default=None),
        "last_heartbeat_received_at": max((row.received_us for row in heartbeat), default=None),
    }
    dotted = values.get("dotted_order")
    if isinstance(dotted, str):
        derived["depth"] = len(parse_dotted_order(dotted)) - 1
    elif derived["is_root"]:
        derived["depth"] = 0
    else:
        derived["depth"] = None  # Needs trace context; see depth().
    return MergedRun(identity, values, derived, winners)


def merge_all(
    events: Iterable[Event], policy: MergePolicy = DEFAULT_POLICY
) -> dict[Identity, MergedRun]:
    """Spec: data-model.md#31-run-identity"""
    groups: dict[Identity, list[Event]] = {}
    for event in events:
        groups.setdefault(event.identity, []).append(event)
    return {identity: merge(group, policy) for identity, group in groups.items()}


def select_identities(rows: Iterable[MergedRun]) -> dict[str, MergedRun]:
    """Select start-bearing then most recently received identity (O4/C2).

    Final ties select the lexicographically smallest full identity.
    Spec: data-model.md#55-derived-fields
    """

    def _rank(row: MergedRun) -> tuple[int, int, bytes, bytes, bytes, bytes, int]:
        identity = row.identity
        received = row.derived.get("last_received_at", 0)
        assert isinstance(received, int)
        return (
            -int(bool(row.derived.get("has_start"))),
            -received,
            identity.workspace_id.bytes,
            identity.project_id.bytes,
            identity.trace_id.bytes,
            identity.run_id.bytes,
            identity.start_us,
        )

    result: dict[str, MergedRun] = {}
    for row in sorted(rows, key=_rank):
        result.setdefault(str(row.identity.run_id), row)
    return result


def forest_parents(trace: Iterable[MergedRun]) -> tuple[dict[str, str | None], set[str]]:
    """Render O4's forest without modifying stored parent relations.

    The returned anomaly set identifies every member of a repaired cycle.
    Spec: data-model.md#6-dotted_order
    """
    rows = select_identities(trace)
    parents = {
        key: str(row.values["parent_run_id"]) if row.values.get("parent_run_id") else None
        for key, row in rows.items()
    }
    anomalies: set[str] = set()
    done: set[str] = set()
    for start in rows:
        chain: list[str] = []
        positions: dict[str, int] = {}
        node: str | None = start
        while node in parents and node not in done:
            assert node is not None
            if node in positions:
                cycle = chain[positions[node] :]
                anomalies.update(cycle)
                root = min(cycle, key=lambda key: (rows[key].identity.start_us, UUID(key).bytes))
                parents[root] = None
                break
            positions[node] = len(chain)
            chain.append(node)
            node = parents[node]
        done.update(chain)
    return parents, anomalies


def depth(run: MergedRun, trace: Iterable[MergedRun]) -> int:
    """Count placeholders and use the deterministic O4 forest for cycles.

    Spec: data-model.md#55-derived-fields
    """
    dotted = run.values.get("dotted_order")
    if isinstance(dotted, str):
        return len(parse_dotted_order(dotted)) - 1
    rows = [
        row
        for row in trace
        if row.identity.workspace_id == run.identity.workspace_id
        and row.identity.trace_id == run.identity.trace_id
    ]
    parents, _ = forest_parents([*rows, run])
    parent = parents.get(str(run.identity.run_id))
    result = 0
    while parent is not None:
        result += 1
        parent = parents.get(parent)
    return result
