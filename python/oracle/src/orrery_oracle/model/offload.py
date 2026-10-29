"""Payload decisions use uncompressed canonical bytes, never a producer's byte count."""

import re
from dataclasses import dataclass
from datetime import timedelta
from typing import Literal

from blake3 import blake3

from .canonical import DEFAULT_POLICY, CanonicalPolicy, Json, canonical_bytes, clean_text
from .events import Identity
from .ids import EPOCH

PAYLOAD_FIELDS = frozenset({"inputs", "outputs", "error", "events", "extra", "serialized"})
_POINTER = re.compile(r"orrery-blob:v1:([0-9]+):([0-9a-fA-F]{64}):([^:]+)\Z")


@dataclass(frozen=True)
class Pointer:
    """Spec: data-model.md#82-pointer-format"""

    size: int
    digest: str
    key: str

    def __str__(self) -> str:
        return f"orrery-blob:v1:{self.size}:{self.digest}:{self.key}"


def parse_pointer(value: str) -> Pointer:
    """Spec: data-model.md#82-pointer-format"""
    match = _POINTER.fullmatch(value)
    if match is None:
        raise ValueError("invalid blob pointer")
    return Pointer(int(match[1]), match[2].lower(), match[3])


def utf8_preview(data: bytes, limit: int) -> str:
    """Spec: data-model.md#81-offload-rule"""
    if limit < 0:
        raise ValueError("negative preview limit")
    data.decode("utf-8")  # Reject invalid source bytes, rather than silently erasing them.
    return data[:limit].decode("utf-8", "ignore")


def list_preview(
    value: str, limit: int = 2048, *, unit: Literal["codepoints", "utf16"] = "codepoints"
) -> str:
    """Spec: data-model.md#56-implementation-in-clickhouse"""
    if limit < 0:
        raise ValueError("negative preview limit")
    value = clean_text(value)
    if unit == "utf16":
        return value.encode("utf-16-le")[: limit * 2].decode("utf-16-le", "ignore")
    return value[:limit]


def metadata_index(
    metadata: dict[str, Json],
    policy: CanonicalPolicy = DEFAULT_POLICY,
    *,
    unit: Literal["bytes", "codepoints"] = "bytes",
) -> dict[str, Json]:
    """Spec: data-model.md#41-fields"""
    result: dict[str, Json] = {}
    for key, value in metadata.items():
        text = (
            clean_text(value) if isinstance(value, str) else canonical_bytes(value, policy).decode()
        )
        result[key] = utf8_preview(text.encode(), 1024) if unit == "bytes" else text[:1024]
    return result


@dataclass(frozen=True)
class Payload:
    """Spec: data-model.md#81-offload-rule"""

    text: str
    pointer: Pointer | None
    full_bytes: bytes


def offload(
    value: Json,
    identity: Identity,
    event_id: str,
    field: str,
    *,
    policy: CanonicalPolicy = DEFAULT_POLICY,
    threshold: int = 65536,
    preview_bytes: int = 8192,
    error_encoding: Literal["json", "raw"] = "json",
) -> Payload:
    """Predict a blob without writing it; full_bytes are the decompressed content.

    Spec: data-model.md#81-offload-rule
    Spec: data-model.md#83-blob-key-layout
    """
    if field not in PAYLOAD_FIELDS or threshold < 0 or preview_bytes < 0:
        raise ValueError("invalid payload field or limits")
    if value is None:
        raise ValueError("null is an absent payload, not an offload candidate")
    if field == "error" and error_encoding == "raw":
        if not isinstance(value, str):
            raise ValueError("error must be text")
        full = clean_text(value).encode()
    else:
        full = canonical_bytes(value, policy)
    if len(full) <= threshold:
        return Payload(full.decode(), None, full)
    date = EPOCH + timedelta(microseconds=identity.start_us)
    key = (
        f"payloads/{identity.workspace_id}/{date:%Y/%m/%d}/{identity.run_id}/"
        f"{event_id}/{field}.json.zst"
    )
    pointer = Pointer(len(full), blake3(full).hexdigest(), key)
    return Payload(utf8_preview(full, preview_bytes), pointer, full)


def verify_payload(pointer: Pointer, decompressed: bytes) -> None:
    """Spec: data-model.md#82-pointer-format"""
    if len(decompressed) != pointer.size or blake3(decompressed).hexdigest() != pointer.digest:
        raise ValueError("blob size or BLAKE3 mismatch")
