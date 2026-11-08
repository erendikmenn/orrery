"""What each layer held for one case, in a shape two cases can be compared by.

A profile holds `{layer: {dimension: {name: value}}}`. Values are numbers, booleans,
strings or sorted lists, so a mock and a real run can be put side by side with no
knowledge of which is which. Every value comes from recorded bytes, the stores or a
read; nothing here predicts anything.
"""

import base64
import json
import statistics
from collections import Counter
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from datetime import datetime
from itertools import pairwise
from pathlib import Path
from typing import Any
from uuid import UUID

from orrery_oracle_live.drivers import Operation, object_json

from orrery_oracle.ledger import attempts, decode
from orrery_oracle.model.canonical import Json

from .predict import RUN_PROTOCOLS
from .recorder import operations_of

Layers = dict[str, dict[str, dict[str, Any]]]
DIMENSIONS = (
    "transport",
    "fields",
    "sizes",
    "nesting",
    "ordering",
    "timing",
    "tokens",
    "unicode",
    "null_empty",
    "shape",
    "errors",
    "offload",
    "jobs",
    "metrics",
    "replay",
    "logs",
    "search",
    "oracle",
)


@dataclass(frozen=True)
class Sent:
    """One recorded send and the operations in its bytes."""

    row: dict[str, Any]
    operations: tuple[Operation, ...]


def sends(ledger: Path) -> list[Sent]:
    """Every run-carrying send of a ledger, in the order it reached the wire."""
    result = []
    for row in attempts(decode(ledger.read_text(encoding="utf-8"))):
        if row.get("protocol") not in RUN_PROTOCOLS:
            continue
        headers = {str(key): str(value) for key, value in object_json(row["headers"]).items()}
        body = base64.b64decode(str(row["body_b64"]))
        operations = operations_of(
            str(row["method"]), str(row["path"]), str(row["protocol"]), body, headers
        )
        result.append(Sent(dict(row), tuple(operations)))
    return sorted(result, key=lambda sent: int(sent.row["sent_at_us"]))


def attribute_value(value: dict[str, Any]) -> Any:
    """An OTLP attribute as a plain value, its numbers as JSON would hold them."""
    for key in ("stringValue", "boolValue", "doubleValue"):
        if key in value:
            return value[key]
    if "intValue" in value:
        return int(value["intValue"])
    if "arrayValue" in value:
        return [attribute_value(item) for item in value["arrayValue"].get("values", [])]
    if "kvlistValue" in value:
        return {
            item["key"]: attribute_value(item["value"])
            for item in value["kvlistValue"].get("values", [])
        }
    return None


def attributes_of(span: dict[str, Any]) -> dict[str, Any]:
    return {item["key"]: attribute_value(item["value"]) for item in span.get("attributes", [])}


def _parsed(value: Any) -> Any:
    """JSON hidden in a string counts as nesting, the way a reader would see it."""
    if isinstance(value, str) and value[:1] in ("{", "["):
        try:
            return json.loads(value)
        except ValueError:
            return value
    return value


def walk(value: Any, depth: int = 0) -> Iterator[tuple[Any, int]]:
    yield value, depth
    if isinstance(value, dict):
        for item in value.values():
            yield from walk(item, depth + 1)
    elif isinstance(value, list):
        for item in value:
            yield from walk(item, depth + 1)


def tally(values: Iterable[Any]) -> dict[str, int]:
    """Sizes, nesting, characters and emptiness of a batch of JSON values."""
    total: Counter[str] = Counter()
    deepest = longest = 0
    for root in values:
        for value, depth in walk(_parsed(root)):
            deepest = max(deepest, depth)
            if value is None:
                total["nulls"] += 1
            elif isinstance(value, str):
                size = len(value.encode("utf-8", "surrogatepass"))
                longest = max(longest, size)
                total["strings"] += 1
                total["string_bytes"] += size
                total["empty_strings"] += value == ""
                total["whitespace_only"] += value != "" and value.strip() == ""
                total["non_ascii_chars"] += sum(ord(char) > 127 for char in value)
                total["astral_chars"] += sum(ord(char) > 0xFFFF for char in value)
                total["control_chars"] += sum(ord(char) < 32 for char in value)
            elif isinstance(value, dict):
                total["empty_objects"] += not value
            elif isinstance(value, list):
                total["empty_lists"] += not value
            elif not isinstance(value, bool) and value == 0:
                total["zero_numbers"] += 1
    return {**total, "deepest": deepest, "longest_string_bytes": longest}


def _time_us(value: Any) -> int | None:
    if not isinstance(value, str) or not value:
        return None
    return int(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() * 1_000_000)


@dataclass(frozen=True)
class WireRun:
    """One run as its producer described it, merged across the operations that named it."""

    run_id: str
    parent: str | None
    start_us: int | None
    end_us: int | None
    error: bool


def wire_runs(operations: list[Operation]) -> dict[str, WireRun]:
    runs: dict[str, WireRun] = {}
    for op in operations:
        fields = dict(op.fields)
        if op.kind == "span":
            key = str(fields["spanId"])
            status = fields.get("status")
            failed = isinstance(status, dict) and status.get("code") == "STATUS_CODE_ERROR"
            start = int(str(fields.get("startTimeUnixNano", 0))) // 1000
            end = int(str(fields.get("endTimeUnixNano", 0))) // 1000
            parent = fields.get("parentSpanId")
            previous = runs.get(key)
            runs[key] = WireRun(
                key,
                str(parent) if parent else None,
                start or None,
                end or (previous.end_us if previous else None),
                failed or bool(previous and previous.error),
            )
        else:
            key = str(fields.get("id"))
            previous = runs.get(key)
            parent = fields.get("parent_run_id") or (previous.parent if previous else None)
            runs[key] = WireRun(
                key,
                str(parent) if parent else None,
                _time_us(fields.get("start_time")) or (previous.start_us if previous else None),
                _time_us(fields.get("end_time")) or (previous.end_us if previous else None),
                bool(fields.get("error")) or bool(previous and previous.error),
            )
    return runs


def _tree(runs: dict[str, WireRun]) -> dict[str, Any]:
    children = Counter(run.parent for run in runs.values() if run.parent in runs)

    def depth(run: WireRun) -> int:
        seen = 0
        while run.parent in runs and seen < 64:
            run, seen = runs[str(run.parent)], seen + 1
        return seen

    return {
        "runs": len(runs),
        "roots": sum(run.parent is None for run in runs.values()),
        "orphans": sum(run.parent is not None and run.parent not in runs for run in runs.values()),
        "deepest": max((depth(run) for run in runs.values()), default=0),
        "widest": max(children.values(), default=0),
    }


def _ordering(operations: list[Operation], runs: dict[str, WireRun]) -> dict[str, Any]:
    """In what order the producer told the story, against the order it happened in."""
    kinds = [op.kind for op in operations]
    named = [str(op.fields.get("id" if op.kind != "span" else "spanId")) for op in operations]
    seen: set[str] = set()
    parent_after_child = 0
    for key in named:
        parent = runs[key].parent
        if parent in runs and parent not in seen:
            parent_after_child += 1
        seen.add(key)
    starts = [start for key in dict.fromkeys(named) if (start := runs[key].start_us)]
    return {
        "kinds": sorted(set(kinds)),
        "operations_per_run": round(len(operations) / max(len(runs), 1), 2),
        "child_sent_before_parent": parent_after_child,
        "sent_in_start_order": starts == sorted(starts),
    }


def _timing(runs: dict[str, WireRun]) -> dict[str, Any]:
    starts = sorted(run.start_us for run in runs.values() if run.start_us)
    ends = [run.end_us for run in runs.values() if run.end_us]
    gaps = [later - earlier for earlier, later in pairwise(starts)]
    durations = [
        run.end_us - run.start_us
        for run in runs.values()
        if run.end_us is not None and run.start_us is not None
    ]
    return {
        "trace_span_ms": round((max(ends) - min(starts)) / 1000, 1) if ends and starts else None,
        "smallest_start_gap_us": min(gaps, default=None),
        "median_run_ms": round(statistics.median(durations) / 1000, 1) if durations else None,
        "runs_ending_before_they_start": sum(duration < 0 for duration in durations),
        "open_runs": sum(run.end_us is None for run in runs.values()),
    }


USAGE_ATTRIBUTE_WORDS = ("token", "cost", "usage")


def _usage_keys(fields: dict[str, Any]) -> set[str]:
    """Every key under a usage object, wherever a producer put it."""
    found: set[str] = set()
    outputs = fields.get("outputs")
    usage = outputs.get("usage_metadata") if isinstance(outputs, dict) else None
    if isinstance(usage, dict):
        for value, _ in walk(usage):
            if isinstance(value, dict):
                found.update(value)
    return found


def _token_total(fields: dict[str, Any], name: str) -> int:
    outputs = fields.get("outputs")
    usage = outputs.get("usage_metadata") if isinstance(outputs, dict) else None
    value = usage.get(name) if isinstance(usage, dict) else None
    return value if isinstance(value, int) else 0


def wire(ledger: Path) -> Layers:
    """L0 and L1: what the bytes said, and what orrery answered."""
    recorded = sends(ledger)
    operations = [op for sent in recorded for op in sent.operations]
    runs = wire_runs(operations)
    payloads: list[Any] = []
    post_fields: set[str] = set()
    patch_fields: set[str] = set()
    span_fields: set[str] = set()
    attributes: set[str] = set()
    metadata: set[str] = set()
    usage: set[str] = set()
    prompt = output = 0
    for op in operations:
        fields = dict(op.fields)
        if op.kind == "span":
            span_fields.update(fields)
            values = attributes_of(fields)
            attributes.update(values)
            payloads.extend(values.values())
            for name, value in values.items():
                if name in ("gen_ai.usage.input_tokens", "input_tokens"):
                    prompt += int(value)
                if name in ("gen_ai.usage.output_tokens", "output_tokens"):
                    output += int(value)
                if any(word in name for word in USAGE_ATTRIBUTE_WORDS):
                    usage.add(name)
        else:
            (post_fields if op.kind == "post" else patch_fields).update(fields)
            payloads.extend(fields.get(key) for key in ("inputs", "outputs", "error", "extra"))
            extra = fields.get("extra")
            described = extra.get("metadata") if isinstance(extra, dict) else None
            if isinstance(described, dict):
                metadata.update(described)
            usage.update(_usage_keys(fields))
            prompt += _token_total(fields, "input_tokens")
            output += _token_total(fields, "output_tokens")
    stats = tally(payloads)
    bodies = [int(sent.row["body_bytes"]) for sent in recorded]
    latency = [
        (int(sent.row["acked_at_us"]) - int(sent.row["sent_at_us"])) / 1000
        for sent in recorded
        if sent.row.get("acked_at_us") is not None
    ]
    agents = {str(object_json(sent.row["headers"]).get("user-agent", "")) for sent in recorded}
    return {
        "L0": {
            "transport": {
                "requests": len(recorded),
                "protocols": sorted({str(sent.row["protocol"]) for sent in recorded}),
                "encodings": sorted(
                    {
                        str(object_json(sent.row["headers"]).get("content-encoding", "none"))
                        for sent in recorded
                    }
                ),
                "operations": len(operations),
                "largest_batch": max((len(sent.operations) for sent in recorded), default=0),
                "producers": sorted({agent.split("/")[0].split(" ")[0] for agent in agents}),
            },
            "fields": {
                "post": sorted(post_fields),
                "patch": sorted(patch_fields),
                "span": sorted(span_fields),
                "attributes": sorted(attributes),
                "metadata": sorted(metadata),
            },
            "sizes": {
                "body_bytes_total": sum(bodies),
                "body_bytes_largest": max(bodies, default=0),
                "string_bytes_total": stats.get("string_bytes", 0),
                "longest_string_bytes": stats.get("longest_string_bytes", 0),
            },
            "nesting": {"deepest_value": stats.get("deepest", 0)},
            "ordering": _ordering(operations, runs),
            "timing": _timing(runs),
            "tokens": {"usage_fields": sorted(usage), "prompt": prompt, "output": output},
            "unicode": {
                name: stats.get(name, 0)
                for name in ("non_ascii_chars", "astral_chars", "control_chars")
            },
            "null_empty": {
                name: stats.get(name, 0)
                for name in (
                    "nulls",
                    "empty_strings",
                    "whitespace_only",
                    "empty_lists",
                    "empty_objects",
                    "zero_numbers",
                )
            },
            "shape": _tree(runs),
            "errors": {"runs_with_error": sum(run.error for run in runs.values())},
        },
        "L1": {
            "transport": {
                "statuses": sorted({str(sent.row.get("status")) for sent in recorded}),
                "unacknowledged": sum(not sent.row.get("acked") for sent in recorded),
            },
            "timing": {
                "median_answer_ms": round(statistics.median(latency), 1) if latency else None
            },
        },
    }


def trace_ids(ledger: Path) -> list[str]:
    """Every trace a ledger named, as orrery stores it."""
    found: set[str] = set()
    for sent in sends(ledger):
        for op in sent.operations:
            fields = op.fields
            if op.kind == "span":
                found.add(str(UUID(hex=str(fields["traceId"]))))
            elif fields.get("trace_id"):
                found.add(str(fields["trace_id"]))
    return sorted(found)


PAYLOADS = ("inputs", "outputs", "error", "events", "extra", "serialized")


def filled(rows: Iterable[dict[str, Json]], ignore: frozenset[str] = frozenset()) -> list[str]:
    """Columns that hold something in at least one row."""
    names: set[str] = set()
    for row in rows:
        for name, value in row.items():
            if value not in (None, "", [], {}, "{}", "[]", 0, "0") and name not in ignore:
                names.add(name)
    return sorted(names)


def stored(probes: Any, workspace: str, traces: list[str], ledger: Path) -> Layers:
    """L2 to L5: the archive, the event rows, the blobs and the merged views."""
    # A workspace holds every channel of a run, so match this case's bytes.
    sent = {base64.b64decode(str(item.row["body_b64"])) for item in sends(ledger)}
    records = [record for record in probes.archives(workspace) if record.body in sent]
    events: list[dict[str, Json]] = []
    merged: list[dict[str, Json]] = []
    listed: list[dict[str, Json]] = []
    for trace in traces:
        events += probes.clickhouse("events", workspace=workspace, trace=trace)
        merged += probes.clickhouse("trace", workspace=workspace, trace=trace)
        listed += probes.clickhouse("list", workspace=workspace, trace=trace)
    per_run = Counter(str(row["run_id"]) for row in events)
    refs = [
        (field, str(row[field + "_ref"]))
        for row in events
        for field in PAYLOADS
        if row.get(field + "_ref")
    ]
    sizes = []
    for _, pointer in refs:
        try:
            sizes.append(len(probes.blob(pointer)))
        except (ValueError, OSError):
            sizes.append(-1)
    previews = [
        len(str(row[name]))
        for row in listed
        for name in ("inputs_preview", "outputs_preview", "error_preview")
        if row.get(name)
    ]
    statuses = Counter(
        "error" if row.get("has_error") else ("success" if row.get("has_end") else "pending")
        for row in listed
    )
    return {
        "L2": {
            "transport": {
                "records": len(records),
                "archived_bytes": sum(len(record.body) for record in records),
                "encodings": sorted({str(record.content_encoding) for record in records}),
            },
        },
        "L3": {
            "fields": {"columns": filled(events)},
            "ordering": {
                "kinds": sorted({str(row["kind"]) for row in events}),
                "events_per_run_most": max(per_run.values(), default=0),
            },
            "shape": {"events": len(events), "runs": len(per_run)},
        },
        "L4": {
            "offload": {
                "fields": sorted({field for field, _ in refs}),
                "blobs": len(refs),
                "bytes_largest": max(sizes, default=0),
                "unreadable": sum(size < 0 for size in sizes),
            },
        },
        "L5": {
            "fields": {
                "trace_view": filled(merged),
                "list_view": filled(listed),
            },
            "shape": {"runs": len(listed), "by_status": dict(sorted(statuses.items()))},
            "sizes": {"longest_preview": max(previews, default=0)},
        },
    }


WORST_FIRST = ("fail", "known_divergence", "spec_gap", "pass", "unchecked")


def judged(layers: Layers, oracle: dict[str, Any], report: dict[str, Any]) -> Layers:
    """The oracle's verdict per layer next to what the layer held, and L13's counted operations."""
    result: Layers = {layer: dict(dimensions) for layer, dimensions in layers.items()}
    for layer, counts in oracle["layers"].items():
        worst = next((status for status in WORST_FIRST if counts.get(status)), "unchecked")
        result.setdefault(layer, {})["oracle"] = {"verdict": worst}
    for check in report["layers"]:
        if check["layer"] == "L13" and isinstance(check.get("observed"), dict):
            result["L13"]["metrics"] = dict(check["observed"])
    return result


def _keys_by_type(runs: Iterable[dict[str, Any]]) -> dict[str, list[str]]:
    keys: dict[str, set[str]] = {}
    for run in runs:
        found = {
            name
            for name, value in run.items()
            if value not in (None, "", [], {})
            and not (isinstance(value, dict) and value.get("value") in (None, {}, []))
        }
        keys.setdefault(str(run.get("run_type")), set()).update(found)
    return {name: sorted(value) for name, value in sorted(keys.items())}


def _payload_forms(runs: Iterable[dict[str, Any]]) -> dict[str, int]:
    forms: Counter[str] = Counter()
    for run in runs:
        for field in ("inputs", "outputs", "error"):
            value = run.get(field)
            if isinstance(value, dict) and "offloaded" in value:
                forms[f"{field}_offloaded" if value["offloaded"] else f"{field}_inline"] += 1
    return dict(sorted(forms.items()))


def _sum(runs: Iterable[dict[str, Any]], name: str) -> Any:
    return sum(float(run.get(name) or 0) for run in runs)


def read(state: dict[str, Any]) -> Layers:
    """L6 to L10, from a snapshot of the public read API."""
    native = [run["native"] for run in state["runs"].values()]
    compat = [run["langsmith"] for run in state["runs"].values()]
    models = [run for run in native if run.get("run_type") in ("llm", "embedding")]
    trees = list(state["trees"].values())
    nodes = [node for tree in trees for node in tree.get("runs", [])]
    totals = state["stats"].get("totals", {})
    return {
        "L6": {
            "fields": {f"keys_{kind}": keys for kind, keys in _keys_by_type(native).items()},
            "offload": _payload_forms(native),
            "tokens": {
                "model_runs": len(models),
                "prompt": _sum(models, "prompt_tokens"),
                "completion": _sum(models, "completion_tokens"),
                "with_cost": sum(run.get("total_cost") is not None for run in models),
                "with_first_token_time": sum(bool(run.get("first_token_time")) for run in models),
            },
            "shape": {
                "run_types": dict(sorted(Counter(r.get("run_type") for r in native).items()))
            },
            "errors": {
                "runs_with_error": sum(run.get("status") == "error" for run in native),
                "error_previews": sum(bool(run.get("error_preview")) for run in native),
            },
        },
        "L7": {
            "fields": {f"keys_{kind}": keys for kind, keys in _keys_by_type(compat).items()},
            "null_empty": {
                "inputs_empty": sum(not run.get("inputs") for run in compat),
                "outputs_empty": sum(not run.get("outputs") for run in compat),
            },
        },
        "L8": {
            "shape": {
                "traces": len(trees),
                "runs": sum(int(tree.get("run_count") or 0) for tree in trees),
                "placeholders": sum(bool(node.get("placeholder")) for node in nodes),
                "deepest": max((int(node.get("depth") or 0) for node in nodes), default=0),
            },
            "tokens": {
                "total": sum(int(tree.get("total_tokens") or 0) for tree in trees),
                "with_cost": sum(tree.get("total_cost") is not None for tree in trees),
            },
        },
        "L9": {"search": state["queries"]},
        "L10": {
            "fields": {"stats": sorted(k for k, v in totals.items() if v is not None)},
            "shape": {
                "threads": len(state["threads"].get("items", [])),
                "run_count": totals.get("run_count"),
            },
        },
    }
