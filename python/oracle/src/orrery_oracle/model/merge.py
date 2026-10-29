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

    has_start: Literal["langsmith", "all_starts"] = "langsmith"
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


def depth(run: MergedRun, trace: Iterable[MergedRun]) -> int:
    """Count a missing parent as a placeholder; refuse cycles as an unresolved spec gap.

    Spec: data-model.md#55-derived-fields
    """
    dotted = run.values.get("dotted_order")
    if isinstance(dotted, str):
        return len(parse_dotted_order(dotted)) - 1
    by_id = {
        str(row.identity.run_id): row
        for row in trace
        if row.identity.workspace_id == run.identity.workspace_id
        and row.identity.trace_id == run.identity.trace_id
    }
    seen = {str(run.identity.run_id)}
    parent = run.values.get("parent_run_id")
    result = 0
    while isinstance(parent, str):
        if parent in seen:
            raise ValueError("spec gap: cycle in parent chain")
        seen.add(parent)
        result += 1
        ancestor = by_id.get(parent)
        parent = ancestor.values.get("parent_run_id") if ancestor else None
    return result
