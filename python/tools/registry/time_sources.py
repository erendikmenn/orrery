"""Validate the reviewed clock/deadline inventory without executing product code."""

from __future__ import annotations

import re
import tomllib
from pathlib import Path
from typing import Any

from .model import strings


def source_path(root: Path, value: object) -> Path:
    """Only repository-relative regular files may supply evidence."""
    if not isinstance(value, str) or not value or Path(value).is_absolute():
        raise ValueError("source file must be repository-relative")
    path = (root / value).resolve()
    if not path.is_relative_to(root.resolve()) or not path.is_file():
        raise ValueError(f"source file is missing or outside repository: {value}")
    return path


def validate_time_sources(path: Path, criteria: set[str], root: Path) -> dict[str, Any]:
    """Check references and exact source anchors; associations are not coverage."""
    data = tomllib.loads(path.read_text())
    if set(data) != {"schema_version", "source"} or data["schema_version"] != 1:
        raise ValueError("time sources require schema_version=1 and source tables")
    if not isinstance(data["source"], list) or not data["source"]:
        raise ValueError("time sources must be a nonempty list")
    seen: set[str] = set()
    site_count = 0
    for record in data["source"]:
        if not isinstance(record, dict) or set(record) != {
            "id",
            "file",
            "criterion_ids",
            "controls",
            "test_control",
            "sites",
        }:
            raise ValueError("malformed time source")
        for field in ("id", "file", "controls", "test_control"):
            if not isinstance(record[field], str) or not record[field].strip():
                raise ValueError(f"time source needs {field}")
        if record["id"] in seen:
            raise ValueError(f"duplicate time source: {record['id']}")
        seen.add(record["id"])
        strings(record["criterion_ids"], "time source criterion_ids", empty=False)
        if not set(record["criterion_ids"]) <= criteria:
            raise ValueError(f"unknown time source criterion: {record['id']}")
        source = source_path(root, record["file"]).read_text()
        lines = source.splitlines()
        sites = record["sites"]
        if not isinstance(sites, list) or not sites:
            raise ValueError("time source needs sites")
        previous = 0
        for site in sites:
            if not isinstance(site, dict) or set(site) != {"function", "line", "code"}:
                raise ValueError("malformed time source site")
            number = site["line"]
            if type(number) is not int or not previous < number <= len(lines):
                raise ValueError("time source sites need unique increasing source lines")
            previous = number
            if not isinstance(site["code"], str) or not site["code"].strip():
                raise ValueError("empty time source anchor")
            if lines[number - 1].strip() != site["code"]:
                raise ValueError(f"stale time source anchor: {record['file']}:{number}")
            function = site["function"]
            if not isinstance(function, str) or not function:
                raise ValueError("time source site needs a function")
            if function != "<module>" and not re.search(
                rf"\b(?:fn|def)\s+{re.escape(function)}\s*(?:\(|<|\[)", source
            ):
                raise ValueError(f"unknown time source function: {record['file']}:{function}")
            site_count += 1
    return {"files": len(seen), "sites": site_count, "sources": data["source"]}
