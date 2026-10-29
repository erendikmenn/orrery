"""Versioned, validated JSON records shared by the importer and reporter."""

from __future__ import annotations

import hashlib
import json
import re
from pathlib import Path
from typing import Any

VERSION = 1
KINDS = {"behaviour", "conformance", "volume"}
POLARITIES = {"positive", "negative", "both", "unspecified"}
LAYERS = {"U", "I", "PU", "PROP", "E2E", "E2E-PY", "E2E-JS", "BB", "CHAOS", "LOAD", "CLI", "AUDIT"}
TIERS = {"push", "nightly", "weekly", "lab", "chaos", "prerelease"}
ORACLES = {
    "SPEC",
    "SCHEMA",
    "REF",
    "SDK",
    "DB",
    "ARCH",
    "BLOB",
    "DIFF",
    "CALC",
    "MODEL",
    "MET",
    "LOG",
    "TIME",
}
PROVENANCE = {"model", "spec-design", "spec-as-implemented", "sdk", "calc", "ref", "unknown"}


def signature(dimensions: dict[str, str], oracles: list[str]) -> str:
    """A dimension tuple plus an oracle set; independent of source, id and order."""
    value = {"dimensions": dimensions, "oracle": sorted(set(oracles))}
    encoded = json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(encoded.encode()).hexdigest()


def parse_json(text: str) -> Any:
    def unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON key: {key}")
            result[key] = value
        return result

    return json.loads(text, object_pairs_hook=unique)


def read_json(path: Path) -> Any:
    return parse_json(path.read_text(encoding="utf-8"))


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True) + "\n")


def strings(value: Any, label: str, *, empty: bool = False) -> None:
    if not isinstance(value, list) or (not value and not empty):
        raise ValueError(f"{label}: expected {'possibly empty ' if empty else ''}string list")
    if any(not isinstance(v, str) or not v for v in value) or len(value) != len(set(value)):
        raise ValueError(f"{label}: invalid or duplicate strings")


def validate(data: Any) -> None:
    """Fail closed on malformed rows, dangling criteria, duplicate ids/signatures."""
    if not isinstance(data, dict) or data.get("schema_version") != VERSION:
        raise ValueError("unsupported registry schema_version")
    counters = data.get("next_ids")
    if (
        not isinstance(counters, dict)
        or set(counters) != {"BHV", "CNF", "VOL"}
        or any(type(v) is not int or v < 1 for v in counters.values())
    ):
        raise ValueError("invalid next_ids allocation counters")
    criteria = data.get("criteria")
    rows = data.get("rows")
    if not isinstance(criteria, list) or not isinstance(rows, list):
        raise ValueError("criteria and rows must be arrays")
    criterion_ids: set[str] = set()
    for criterion in criteria:
        if not isinstance(criterion, dict) or not isinstance(criterion.get("id"), str):
            raise ValueError("invalid criterion")
        cid = criterion["id"]
        if cid in criterion_ids or not re.fullmatch(r"[A-Z]+-\d{3}", cid):
            raise ValueError(f"duplicate or invalid criterion: {cid}")
        criterion_ids.add(cid)
        if criterion.get("priority") not in {"P0", "P1", "P2"}:
            raise ValueError(f"{cid}: invalid priority")
        strings(criterion.get("layer"), f"{cid}.layer")
        strings(criterion.get("oracle"), f"{cid}.oracle")
        if not set(criterion["layer"]) <= LAYERS or not set(criterion["oracle"]) <= ORACLES:
            raise ValueError(f"{cid}: unknown layer or oracle")
    ids: set[str] = set()
    signatures: set[str] = set()
    sources: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise ValueError("row must be an object")
        rid = row.get("id")
        if not isinstance(rid, str) or not re.fullmatch(r"(?:BHV|CNF|VOL)-\d{4,}", rid):
            raise ValueError("invalid row id")
        if rid in ids:
            raise ValueError(f"duplicate id: {rid}")
        ids.add(rid)
        prefix, number = rid.split("-")
        if int(number) >= counters[prefix]:
            raise ValueError(f"{rid}: allocation counter would reuse an id")
        if row.get("kind") not in KINDS or row.get("polarity") not in POLARITIES:
            raise ValueError(f"{rid}: invalid kind or polarity")
        if not rid.startswith(
            {"behaviour": "BHV", "conformance": "CNF", "volume": "VOL"}[row["kind"]]
        ):
            raise ValueError(f"{rid}: kind disagrees with id")
        for key in ("criterion_ids", "areas", "layer", "oracle", "provenance", "tier"):
            strings(row.get(key), f"{rid}.{key}", empty=key == "criterion_ids")
        if (
            not set(row["layer"]) <= LAYERS
            or not set(row["oracle"]) <= ORACLES
            or not set(row["tier"]) <= TIERS
        ):
            raise ValueError(f"{rid}: unknown layer, oracle or tier")
        if not set(row["criterion_ids"]) <= criterion_ids:
            raise ValueError(f"{rid}: unknown criterion ids")
        if any(p not in PROVENANCE and not p.startswith("external:") for p in row["provenance"]):
            raise ValueError(f"{rid}: unknown oracle provenance")
        status = row.get("status")
        if status not in {"planned", "active", "establishes", "excluded"} and not (
            isinstance(status, str) and re.fullmatch(r"blocked:D\d+", status)
        ):
            raise ValueError(f"{rid}: invalid status")
        if row.get("owner") is not None and not isinstance(row["owner"], str):
            raise ValueError(f"{rid}: invalid owner")
        if status == "active" and not row.get("owner"):
            raise ValueError(f"{rid}: active row needs an owner")
        dimensions = row.get("dimensions")
        if (
            not isinstance(dimensions, dict)
            or not dimensions
            or any(
                not isinstance(k, str) or not isinstance(v, str) or not v
                for k, v in dimensions.items()
            )
        ):
            raise ValueError(f"{rid}: invalid dimensions")
        expected = signature(dimensions, row["oracle"])
        if row.get("signature") != expected:
            raise ValueError(f"{rid}: signature does not match dimensions and oracles")
        if expected in signatures:
            raise ValueError(f"duplicate signature: {rid}")
        signatures.add(expected)
        if not isinstance(row.get("sources"), list) or not row["sources"]:
            raise ValueError(f"{rid}: sources required")
        if status == "active" and any(s.get("id", "").startswith("RB:C-") for s in row["sources"]):
            deadline = row.get("recovery_deadline_s")
            if (
                not isinstance(deadline, (int, float))
                or isinstance(deadline, bool)
                or not 0 < deadline < float("inf")
            ):
                raise ValueError(f"{rid}: active chaos row needs a finite recovery_deadline_s")
        for source in row["sources"]:
            if not isinstance(source, dict) or any(
                not isinstance(source.get(key), str) or not source[key]
                for key in ("id", "source_file", "section", "description")
            ):
                raise ValueError(f"{rid}: malformed source")
            if source["id"] in sources:
                raise ValueError(f"duplicate source id: {source['id']}")
            sources.add(source["id"])
            if type(source.get("line")) is not int or source["line"] < 1:
                raise ValueError(f"{rid}: invalid source line")
            if Path(source["source_file"]).name != source["source_file"]:
                raise ValueError(f"{rid}: source_file must be a basename")
