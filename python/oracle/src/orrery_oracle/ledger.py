"""Versioned JSONL ledger for producers, audit consumers, and trace reports.

A request record preserves L0, operation records preserve predictions, and an
answer record preserves L1. The (req, attempt) pair joins them without conflating
client correlation IDs with the archive's server-assigned request_id.
"""

import base64
import hashlib
import re
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import Literal

from blake3 import blake3

from .model.canonical import DEFAULT_POLICY, CanonicalPolicy, Json, canonical_bytes, dumps, loads

_SAFE_HEADERS = frozenset(
    {
        "content-type",
        "content-encoding",
        "langsmith-project",
        "x-request-id",
        "retry-after",
        "grpc-encoding",
        "x-tenant-id",
        "x-workspace-id",
    }
)
_HASH = re.compile(r"blake3:[0-9a-f]{64}\Z")
RecordKind = Literal["request", "operation", "answer", "observation"]


def field_hashes(
    fields: Mapping[str, Json], policy: CanonicalPolicy = DEFAULT_POLICY
) -> dict[str, Json]:
    """Campaign RB 1.2 / O1: null is explicit absence, not the digest of JSON null."""
    return {
        name: None
        if value is None
        else "blake3:" + blake3(canonical_bytes(value, policy)).hexdigest()
        for name, value in fields.items()
    }


def safe_headers(headers: Mapping[str, str]) -> dict[str, Json]:
    """Allowlist transport metadata; credential headers never enter the ledger."""
    return {name.lower(): value for name, value in headers.items() if name.lower() in _SAFE_HEADERS}


@dataclass(frozen=True)
class LedgerRecord:
    """One operation or answer, with optional L0 requests and layer observations."""

    kind: RecordKind
    req: str
    attempt: int
    data: dict[str, Json]

    def to_json(self) -> dict[str, Json]:
        """Return the versioned wire record without flattening reserved envelope keys."""
        return {
            "v": 1,
            "kind": self.kind,
            "req": self.req,
            "attempt": self.attempt,
            "data": self.data,
        }


def request_record(
    req: str,
    attempt: int,
    *,
    method: str,
    path: str,
    body: bytes,
    sent_at_us: int,
    protocol: str,
    workspace: str,
    scenario: str,
    headers: Mapping[str, str] | None = None,
    process: str = "A",
) -> LedgerRecord:
    """Preserve bytes and a digest; the caller supplies synthetic or scrubbed content."""
    return LedgerRecord(
        "request",
        req,
        attempt,
        {
            "method": method,
            "path": path,
            "body_b64": base64.b64encode(body).decode(),
            "body_sha256": hashlib.sha256(body).hexdigest(),
            "body_bytes": len(body),
            "sent_at_us": sent_at_us,
            "protocol": protocol,
            "workspace": workspace,
            "scenario": scenario,
            "process": process,
            "headers": safe_headers(headers or {}),
        },
    )


def operation_record(
    req: str,
    attempt: int,
    index: int,
    *,
    kind: str,
    fields: Mapping[str, Json],
    expect: str = "accept",
    model: dict[str, Json] | None = None,
    policy: CanonicalPolicy = DEFAULT_POLICY,
) -> LedgerRecord:
    """Hash every provided field; optional model data makes small logs self-contained."""
    data: dict[str, Json] = {
        "index": index,
        "kind": kind,
        "fields": field_hashes(fields, policy),
        "expect": expect,
    }
    if model is not None:
        data["model"] = model
    return LedgerRecord("operation", req, attempt, data)


def answer_record(
    req: str,
    attempt: int,
    *,
    status: int | None,
    acked_at_us: int,
    body: Json = None,
    headers: Mapping[str, str] | None = None,
) -> LedgerRecord:
    """Record HTTP status or None for transport failure; per-op acceptance is separate."""
    return LedgerRecord(
        "answer",
        req,
        attempt,
        {
            "status": status,
            "acked_at_us": acked_at_us,
            "body": body,
            "headers": safe_headers(headers or {}),
        },
    )


def _int(value: Json, name: str, minimum: int = 0) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value < minimum:
        raise ValueError(f"invalid ledger {name}")
    return value


def validate(record: LedgerRecord) -> None:
    """Validate a ledger line before it can become audit evidence."""
    if not record.req or record.attempt < 1:
        raise ValueError("invalid ledger request identity")
    data = record.data
    if record.kind in {"request", "answer"}:
        headers = data.get("headers", {})
        if not isinstance(headers, dict) or headers.keys() - _SAFE_HEADERS:
            raise ValueError("unsafe ledger headers")
    if record.kind == "request":
        for name in ("method", "path", "protocol", "workspace", "scenario", "process"):
            if not isinstance(data.get(name), str):
                raise ValueError(f"missing ledger {name}")
        _int(data.get("sent_at_us"), "sent_at_us")
        encoded = data.get("body_b64")
        if not isinstance(encoded, str):
            raise ValueError("missing ledger body")
        body = base64.b64decode(encoded, validate=True)
        if len(body) != data.get("body_bytes") or hashlib.sha256(body).hexdigest() != data.get(
            "body_sha256"
        ):
            raise ValueError("ledger body digest or length mismatch")
    elif record.kind == "operation":
        _int(data.get("index"), "operation index")
        fields = data.get("fields")
        if not isinstance(fields, dict) or any(
            value is not None and (not isinstance(value, str) or not _HASH.fullmatch(value))
            for value in fields.values()
        ):
            raise ValueError("ledger fields must be BLAKE3 hashes or null")
        if not isinstance(data.get("expect"), str) or not isinstance(data.get("kind"), str):
            raise ValueError("missing operation expectation or kind")
    elif record.kind == "answer":
        status = data.get("status")
        if status is not None and not 100 <= _int(status, "status") <= 599:
            raise ValueError("invalid ledger status")
        _int(data.get("acked_at_us"), "acked_at_us")
    elif record.kind == "observation":
        layer = data.get("layer")
        if not isinstance(layer, str) or not re.fullmatch(r"L(?:[0-9]|1[0-5])", layer):
            raise ValueError("invalid observation layer")
    else:
        raise ValueError("unknown ledger kind")


def encode(records: Iterable[LedgerRecord]) -> str:
    """Serialize JSON Lines without serializing authentication material."""
    lines = []
    for record in records:
        validate(record)
        lines.append(dumps(record.to_json()))
    return "\n".join(lines) + ("\n" if lines else "")


def decode(text: str) -> list[LedgerRecord]:
    """Read the v1 discriminated-record format; never silently upgrade an unknown version."""
    records = []
    for line in text.splitlines():
        if not line.strip():
            continue
        value = loads(line)
        if not isinstance(value, dict) or value.keys() != {"v", "kind", "req", "attempt", "data"}:
            raise ValueError("invalid ledger envelope")
        if _int(value["v"], "version") != 1:
            raise ValueError("unsupported ledger version")
        kind, req, data = value["kind"], value["req"], value["data"]
        if (
            kind not in ("request", "operation", "answer", "observation")
            or not isinstance(req, str)
            or not isinstance(data, dict)
        ):
            raise ValueError("invalid ledger record")
        assert isinstance(kind, str)
        # Narrow the validated discriminant without accepting arbitrary strings.
        typed_kind: RecordKind
        if kind == "request":
            typed_kind = "request"
        elif kind == "operation":
            typed_kind = "operation"
        elif kind == "answer":
            typed_kind = "answer"
        else:
            typed_kind = "observation"
        record = LedgerRecord(typed_kind, req, _int(value["attempt"], "attempt", 1), data)
        validate(record)
        records.append(record)
    return records


def attempts(records: Iterable[LedgerRecord]) -> list[dict[str, Json]]:
    """Project to campaign RB 1.2 request-attempt rows, retaining an unacknowledged tail.

    202 on a batch does not mean every operation was accepted: `expect` remains
    per-operation. A 409 counts as acknowledged only for a single run create.
    """
    groups: dict[tuple[str, int], dict[str, Json]] = {}
    kinds: dict[tuple[str, int], set[str]] = {}
    indices: dict[tuple[str, int], set[int]] = {}
    for record in records:
        validate(record)
        key = (record.req, record.attempt)
        row = groups.setdefault(key, {"req": record.req, "attempt": record.attempt, "ops": []})
        seen = kinds.setdefault(key, set())
        if record.kind in {"request", "answer"} and record.kind in seen:
            raise ValueError("duplicate request or answer record")
        seen.add(record.kind)
        if record.kind == "request":
            row.update(record.data)
        elif record.kind == "answer":
            row.update(
                {
                    "status": record.data["status"],
                    "acked_at_us": record.data["acked_at_us"],
                    "answer": record.data,
                }
            )
        elif record.kind == "operation":
            index = _int(record.data.get("index"), "index")
            used = indices.setdefault(key, set())
            if index in used:
                raise ValueError("duplicate operation index")
            used.add(index)
            ops = row["ops"]
            assert isinstance(ops, list)
            ops.append(record.data)
    for key, row in groups.items():
        if "request" not in kinds[key]:
            raise ValueError("ledger operation or answer has no request")
        sent, acked = row["sent_at_us"], row.get("acked_at_us")
        assert isinstance(sent, int)
        if isinstance(acked, int):
            if acked < sent:
                raise ValueError("answer precedes request")
            row["latency_us"] = acked - sent
        status = row.get("status")
        row["acked"] = isinstance(status, int) and (
            200 <= status < 300 or (status == 409 and row.get("protocol") == "langsmith-run")
        )
        ops = row["ops"]
        assert isinstance(ops, list)
        ops.sort(key=lambda op: _int(op.get("index"), "index") if isinstance(op, dict) else -1)
    return list(groups.values())
