"""Sorted JSON Lines on disk; the model and reports retain their logical schema."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from .model import VERSION, parse_json, read_json, validate, write_json

FAMILY_FILES = {kind: f"{kind}.jsonl" for kind in ("behaviour", "conformance", "volume")}


def read_records(path: Path) -> list[dict[str, Any]]:
    """Require one object per physical line, with strictly increasing unique IDs."""
    records: list[dict[str, Any]] = []
    previous = ""
    with path.open(encoding="utf-8") as stream:
        for number, line in enumerate(stream, 1):
            try:
                record = parse_json(line)
                if not isinstance(record, dict) or not isinstance(record.get("id"), str):
                    raise ValueError("record must be an object with a string id")
                if not record["id"] or record["id"] <= previous:
                    raise ValueError("ids must be nonempty, unique and sorted")
            except ValueError as error:
                raise ValueError(f"{path.name}:{number}: {error}") from error
            previous = record["id"]
            records.append(record)
    return records


def write_records(path: Path, records: list[dict[str, Any]]) -> None:
    """Canonical JSON objects, sorted by id, one per LF-terminated physical line."""
    ids = [r.get("id") for r in records]
    if any(not isinstance(rid, str) or not rid for rid in ids) or len(ids) != len(set(ids)):
        raise ValueError("record ids must be nonempty, unique strings")
    contents = "".join(
        json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n"
        for record in sorted(records, key=lambda r: r["id"])
    )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents, encoding="utf-8")


def read_meta(directory: Path, reserved: set[str]) -> dict[str, Any]:
    meta = read_json(directory / "meta.json")
    if not isinstance(meta, dict) or meta.get("schema_version") != VERSION:
        raise ValueError("unsupported metadata schema_version")
    if reserved & meta.keys():
        raise ValueError("meta.json must not embed record collections")
    return meta


def read_registry(directory: Path) -> dict[str, Any]:
    data = read_meta(directory, {"criteria", "rows"})
    data["criteria"] = read_records(directory / "criteria.jsonl")
    rows = []
    for kind, filename in FAMILY_FILES.items():
        records = read_records(directory / filename)
        if any(record.get("kind") != kind for record in records):
            raise ValueError(f"{filename}: record kind does not match its family file")
        rows.extend(records)
    data["rows"] = sorted(rows, key=lambda r: r["id"])
    validate(data)
    return data


def write_registry(directory: Path, data: dict[str, Any]) -> None:
    validate(data)
    write_records(directory / "criteria.jsonl", data["criteria"])
    for kind, filename in FAMILY_FILES.items():
        write_records(directory / filename, [r for r in data["rows"] if r["kind"] == kind])
    write_json(
        directory / "meta.json", {k: v for k, v in data.items() if k not in {"criteria", "rows"}}
    )


def read_dedup(directory: Path) -> dict[str, Any]:
    data = read_meta(directory, {"groups", "amendments"})
    groups = read_records(directory / "groups.jsonl")
    if any("key" in group for group in groups):
        raise ValueError("dedup groups use id on disk, not a second key field")
    data["groups"] = [
        {"key": group["id"], **{k: v for k, v in group.items() if k != "id"}} for group in groups
    ]
    data["amendments"] = {
        record["id"]: {k: v for k, v in record.items() if k != "id"}
        for record in read_records(directory / "amendments.jsonl")
    }
    return data


def write_dedup(directory: Path, data: dict[str, Any]) -> None:
    if data.get("schema_version") != VERSION:
        raise ValueError("unsupported dedup schema_version")
    if any("id" in group for group in data["groups"]) or any(
        "id" in amendment for amendment in data.get("amendments", {}).values()
    ):
        raise ValueError("id is reserved for dedup JSON Lines record identifiers")
    write_records(
        directory / "groups.jsonl",
        [
            {"id": group["key"], **{k: v for k, v in group.items() if k != "key"}}
            for group in data["groups"]
        ],
    )
    write_records(
        directory / "amendments.jsonl",
        [{"id": sid, **amendment} for sid, amendment in data.get("amendments", {}).items()],
    )
    write_json(
        directory / "meta.json",
        {k: v for k, v in data.items() if k not in {"groups", "amendments"}},
    )
