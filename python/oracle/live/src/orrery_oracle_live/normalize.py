"""Declared tracing subset, derived solely from data-model 3-9 and LS 4.

Unknown wire fields are rejected instead of silently claiming model coverage.
Server-assigned fields come only from a validated archive envelope.
"""

from contextlib import suppress
from dataclasses import dataclass
from datetime import timedelta
from decimal import Decimal
from typing import Literal
from uuid import UUID

from orrery_oracle.model.canonical import Json, dumps, loads
from orrery_oracle.model.events import (
    Envelope,
    Event,
    Identity,
    event_kind,
    make_event,
    timestamp_us,
)
from orrery_oracle.model.ids import EPOCH, otel_ids, parse_dotted_order
from orrery_oracle.model.offload import (
    PAYLOAD_FIELDS,
    Payload,
    metadata_index,
    offload,
    utf8_preview,
)
from orrery_oracle.model.redaction import DEFAULT_REDACTED, redact
from orrery_oracle.model.usage import langsmith_usage, otel_usage

from . import span_mapping
from .drivers import Operation, object_json

# The mapping rules this model was read against, per protocol family. Any other version
# stops at the archive boundary, so nobody runs the model on rules nobody read; README.md
# says what each version changed and how the model answers it.
REVIEWED_RULES = {"langsmith": 5, "otlp": 8}

SCALARS = (
    "name",
    "run_type",
    "parent_run_id",
    "dotted_order",
    "reference_example_id",
    "thread_id",
    "model",
    "provider",
)
JSON_FIELDS = ("usage_details", "attributes", "links")
NUMBERS = (
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "prompt_cost",
    "completion_cost",
    "total_cost",
)
TIMES = (
    "start_time",
    "end_time",
    "first_token_time",
    "event_time",
    "received_at",
    "first_event_time",
    "last_event_time",
    "first_received_at",
    "last_received_at",
    "last_heartbeat_at",
    "last_heartbeat_received_at",
)


def reviewed_rules(protocol: str) -> int:
    return REVIEWED_RULES["otlp" if protocol.startswith("otlp") else "langsmith"]


def iso(microseconds: int) -> str:
    return (
        (EPOCH + timedelta(microseconds=microseconds))
        .isoformat(timespec="microseconds")
        .replace("+00:00", "Z")
    )


def raw_value(value: Json) -> Json:
    """Section 4.1: every string longer than 8 KiB is cut, in an array too."""
    if isinstance(value, list):
        return [raw_value(item) for item in value]
    return utf8_preview(value.encode(), 8192) if isinstance(value, str) else value


def strings(value: Json) -> list[str]:
    if isinstance(value, list):
        return [text for item in value for text in strings(item)]
    return [value] if isinstance(value, str) else []


def timestamp(value: Json) -> int:
    if not isinstance(value, str | int) or isinstance(value, bool):
        raise ValueError("expected wire timestamp")
    return timestamp_us(value)


@dataclass(frozen=True)
class Prediction:
    event: Event
    payloads: dict[str, Payload]

    def row(self) -> dict[str, Json]:
        event = self.event
        identity = event.identity
        result: dict[str, Json] = {
            key: None
            for key in (
                *SCALARS,
                *JSON_FIELDS,
                *NUMBERS,
                "end_time",
                "first_token_time",
                *PAYLOAD_FIELDS,
                *(key + "_ref" for key in PAYLOAD_FIELDS),
            )
        }
        result.update({"tags": [], "tags_set": 0, "metadata": {}, "metadata_set": 0})
        result.update(event.values)
        for field, empty in (("tags", []), ("metadata", {})):
            if result.get(field) is None:
                result[field] = empty
        result.update(
            {
                "workspace_id": str(identity.workspace_id),
                "project_id": str(identity.project_id),
                "trace_id": str(identity.trace_id),
                "run_id": str(identity.run_id),
                "start_time": identity.start_us,
                "event_id": str(event.event_id),
                "request_id": str(event.request_id),
                "seq": event.seq,
                "received_at": event.received_us,
                "event_time": event.event_us,
                "kind": event.kind,
                "source": event.source,
            }
        )
        return result


def normalize(
    op: Operation,
    envelope: Envelope,
    index: int,
    *,
    error_encoding: Literal["json", "raw"] = "json",
) -> Prediction:
    fields = op.fields
    values: dict[str, Json] = {}
    source: Literal["langsmith", "otlp"] = "langsmith" if op.kind != "span" else "otlp"
    if envelope.mapping_rules != REVIEWED_RULES[source]:
        raise ValueError("unsupported mapping rules version; update the independent model")
    if source == "langsmith":
        # LangSmith rules 5: a patch's empty `extra` provides nothing (LS 4.2, data-model 5.3).
        if op.kind == "patch" and fields.get("extra") == {}:
            fields = {key: value for key, value in fields.items() if key != "extra"}
        supported = {
            "id",
            "trace_id",
            "session_id",
            "start_time",
            "end_time",
            "tags",
            *SCALARS,
            *PAYLOAD_FIELDS,
        }
        if fields.keys() - supported:
            raise ValueError(
                "outside declared LangSmith model subset: " + str(fields.keys() - supported)
            )
        dotted = str(fields["dotted_order"])
        parts = parse_dotted_order(dotted)
        identity = Identity(
            envelope.workspace_id,
            UUID(str(fields["session_id"])),
            UUID(str(fields["trace_id"])),
            UUID(str(fields["id"])),
            parts[-1].start_us,
        )
        values.update(
            {key: fields[key] for key in (*SCALARS, "tags", *PAYLOAD_FIELDS) if key in fields}
        )
        if fields.get("end_time") is not None:
            values["end_time"] = timestamp(fields["end_time"])
        extra = fields.get("extra")
        if isinstance(extra, dict):
            # Every provided `extra` sets the map: one without `metadata` provides an empty one.
            metadata = extra.get("metadata")
            values["metadata"] = metadata_index(metadata) if isinstance(metadata, dict) else {}
            if isinstance(metadata, dict):
                values["model"] = metadata.get("ls_model_name")
                values["provider"] = metadata.get("ls_provider")
                for key in ("thread_id", "session_id", "conversation_id"):
                    candidate = metadata.get(key)
                    if isinstance(candidate, str) and candidate and len(candidate.encode()) <= 1024:
                        values["thread_id"] = candidate
                        break
        values.update(langsmith_usage(fields.get("outputs"), extra))
    else:
        attributes: dict[str, Json] = {}
        attrs = fields.get("attributes", [])
        if not isinstance(attrs, list):
            raise ValueError("attributes must be an array")
        for item in attrs:
            entry = object_json(item)
            attributes[str(entry["key"])] = span_mapping.value_of(entry["value"])
        attributes, removed = redact(attributes, DEFAULT_REDACTED)
        span_mapping.declare(attributes)
        trace, run, parent = otel_ids(
            bytes.fromhex(str(fields["traceId"])),
            bytes.fromhex(str(fields["spanId"])),
            bytes.fromhex(str(fields.get("parentSpanId", ""))),
        )
        identity = Identity(
            envelope.workspace_id,
            UUID(str(attributes["langsmith.trace.session_id"])),
            trace,
            run,
            int(str(fields["startTimeUnixNano"])) // 1000,
        )
        assembled = span_mapping.metadata(attributes)
        values.update(
            {
                "name": fields.get("name", ""),
                "run_type": span_mapping.run_type(attributes, op.scope),
                "parent_run_id": str(parent) if parent else None,
                "metadata": metadata_index(assembled),
                "extra": {"metadata": assembled},
            }
        )
        for field, value in (
            ("model", span_mapping.model(attributes)),
            ("provider", span_mapping.provider(attributes)),
            (
                "first_token_time",
                span_mapping.first_token_time(attributes, identity.start_us, op.scope),
            ),
            ("thread_id", span_mapping.thread_id(attributes, assembled)),
        ):
            if value is not None:
                values[field] = value
        if int(str(fields.get("endTimeUnixNano", "0"))):
            values["end_time"] = int(str(fields["endTimeUnixNano"])) // 1000
        for field, attr, fallback in (
            ("inputs", "input", span_mapping.inputs),
            ("outputs", "output", span_mapping.outputs),
        ):
            value = attributes.get(attr + ".value")
            if isinstance(value, str) and value:
                decoded = (
                    loads(value)
                    if attributes.get(attr + ".mime_type") == "application/json"
                    else value
                )
                values[field] = decoded if isinstance(decoded, dict) else {attr: decoded}
            else:
                last = fallback(attributes)
                if last is not None:
                    values[field] = last
        raw_attrs: dict[str, Json] = {key: raw_value(value) for key, value in attributes.items()}
        raw: dict[str, Json] = {"kind": "unspecified"}
        if raw_attrs:
            raw["span"] = raw_attrs
        truncated: list[Json] = [
            key
            for key, value in attributes.items()
            if any(len(text.encode()) > 8192 for text in strings(value))
        ]
        if truncated:
            raw["truncated"] = {"span": sorted(truncated, key=str)}
        if removed:
            redacted: list[Json] = list(removed)
            raw["redacted"] = {"span": redacted}
        values["attributes"] = raw
        values.update(
            otel_usage(
                attributes,
                embedding=span_mapping.is_embedding(attributes),
                producer=span_mapping.producer(attributes, op.scope),
            )
        )
    kind = event_kind(source, create=op.kind == "post", has_end=values.get("end_time") is not None)
    # Construct identity/event id before deriving the offload key.
    preliminary = make_event(identity, envelope, index, kind, source, values)
    payloads: dict[str, Payload] = {}
    for key in PAYLOAD_FIELDS:
        value = values.get(key)
        if value is not None:
            payload = offload(
                value, identity, str(preliminary.event_id), key, error_encoding=error_encoding
            )
            payloads[key] = payload
            values[key], values[key + "_ref"] = (
                payload.text,
                str(payload.pointer) if payload.pointer else None,
            )
    for key in ("metadata", "tags"):
        values[key + "_set"] = int(values.get(key) is not None)
    for key in JSON_FIELDS:
        if values.get(key) is not None:
            values[key] = dumps(values[key])
    return Prediction(make_event(identity, envelope, index, kind, source, values), payloads)


def by_value(value: Json) -> Json:
    """Non-integer numbers as binary64 values: an OTLP double has no lexeme."""
    if isinstance(value, dict):
        return {key: by_value(item) for key, item in value.items()}
    if isinstance(value, list):
        return [by_value(item) for item in value]
    if isinstance(value, Decimal):
        return float(value)
    return value


def stored(row: dict[str, Json]) -> dict[str, Json]:
    """Physical timestamp/JSON representation only; no production normalization logic."""
    result = dict(row)
    for key in TIMES:
        value = result.get(key)
        if isinstance(value, str):
            result[key] = timestamp_us(value.replace(" ", "T") + ("Z" if "T" not in value else ""))
    # Key order and whitespace are physical, number tokens are kept (G1): compare
    # canonical JSON. An OTLP row's numbers compare by binary64 value, since a
    # double has no lexeme and the model spells it as Python does (ADR 0036).
    otlp = row.get("source") == "otlp" or row.get("attributes") not in (None, "")
    for key in (
        *JSON_FIELDS,
        *PAYLOAD_FIELDS,
        "inputs_preview",
        "outputs_preview",
        "error_preview",
    ):
        value = result.get(key)
        if isinstance(value, str) and result.get(key + "_ref") is None:
            with suppress(ValueError):  # error may be raw under the explicit policy.
                decoded = loads(value)
                if otlp and key in JSON_FIELDS:
                    decoded = by_value(decoded)
                result[key] = dumps(decoded)
    for key in ("has_start", "is_root"):
        if key in result:
            result[key] = bool(result[key])
    return result
