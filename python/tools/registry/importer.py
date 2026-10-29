"""Import the five campaign catalogs without depending on them at report time."""

from __future__ import annotations

import re
from collections import defaultdict
from pathlib import Path
from typing import Any

from .model import VERSION, signature, validate

FILES = {
    "AC": "01-acceptance-criteria.md",
    "IO": "02-input-output-tracing.md",
    "SC": "03-scenario-catalog.md",
    "SEC": "04-security-plan.md",
    "RB": "05-robustness-plan.md",
}
ID = re.compile(r"[A-Z][A-Z0-9]*(?:-[A-Z][A-Z0-9]*)*-\d+(?:-[A-Z])?")
LAYERS = re.compile(r"\b(?:E2E-PY|E2E-JS|E2E|CHAOS|LOAD|AUDIT|PROP|CLI|BB|PU|I|U)\b")
ORACLES = re.compile(r"\b(?:SPEC|SCHEMA|REF|SDK|DB|ARCH|BLOB|DIFF|CALC|MODEL|MET|LOG|TIME)\b")
PROVENANCE = {"MODEL": "model", "SPEC": "spec-design", "SDK": "sdk", "CALC": "calc", "REF": "ref"}


def cells(line: str) -> list[str]:
    """Split Markdown tables, preserving escaped and inline-code pipes."""
    result: list[str] = []
    current = ""
    fence = 0
    pos = 0
    while pos < len(line):
        char = line[pos]
        if char == "\\" and pos + 1 < len(line) and line[pos + 1] == "|":
            current += "|"
            pos += 2
            continue
        if char == "`":
            end = pos
            while end < len(line) and line[end] == "`":
                end += 1
            size = end - pos
            if fence == 0:
                fence = size
            elif fence == size:
                fence = 0
            current += line[pos:end]
            pos = end
            continue
        if char == "|" and fence == 0:
            result.append(current.strip())
            current = ""
        else:
            current += char
        pos += 1
    result.append(current.strip())
    return result[1:-1]


def tables(text: str) -> list[tuple[int, str, list[str], list[str]]]:
    result = []
    section = ""
    header: list[str] = []
    for number, line in enumerate(text.splitlines(), 1):
        if line.startswith("#"):
            section = line.lstrip("# ")
        if not line.startswith("|"):
            header = []
            continue
        values = cells(line)
        if not header:
            header = values
        elif all(re.fullmatch(r":?-+:?", v.replace(" ", "")) for v in values):
            continue
        else:
            if len(values) != len(header):
                raise ValueError(
                    f"line {number}: table has {len(values)} cells, expected {len(header)}"
                )
            result.append((number, section, header, values))
    return result


def criterion_refs(text: str) -> list[str]:
    """Expand AC's AREA-001/002 and AREA-001..003 shorthand without area guessing."""
    result: set[str] = set()
    pattern = r"\b([A-Z]+)-(\d{3}(?:(?:/|\.\.|[\u2013\u2212])(?:[A-Z]+-)?\d{3})*)"
    for match in re.finditer(pattern, text):
        area, tail = match.groups()
        previous: int | None = None
        separator = ""
        for part in re.split(r"(/|\.\.|[\u2013\u2212])", tail):
            if part in {"/", "..", "\u2013", "\u2212"}:
                separator = part
                continue
            number = int(part.removeprefix(area + "-"))
            if previous is not None and separator in {"..", "\u2013", "\u2212"}:
                if number < previous:
                    raise ValueError("descending criterion range")
                result.update(f"{area}-{n:03}" for n in range(previous, number + 1))
            else:
                result.add(f"{area}-{number:03}")
            previous = number
    return sorted(result)


def source(catalog: str, sid: str, line: int, section: str, description: str) -> dict[str, Any]:
    return {
        "id": f"{catalog}:{sid}",
        "source_file": FILES[catalog],
        "line": line,
        "section": section,
        "description": description,
    }


def candidate(src: dict[str, Any], *, kind: str = "behaviour", **fields: Any) -> dict[str, Any]:
    return {
        "source": src,
        "kind": kind,
        "criterion_ids": [],
        "areas": [],
        "layer": ["BB"],
        "oracle": ["SPEC"],
        "provenance": ["spec-design"],
        "polarity": "unspecified",
        "tier": ["nightly"],
        "status": "planned",
        **fields,
    }


def security_cases(text: str) -> list[dict[str, Any]]:
    """Number prose cases by section; retain multi-line case input and expectation."""
    result: list[dict[str, Any]] = []
    section = ""
    section_id = ""
    blocks: list[tuple[int, str]] = []

    def finish() -> None:
        selected = []
        for number, block in blocks:
            # T/A/M/E/S bullets describe targets, methods and severity, not cases.
            if re.match(r"- \*\*(?:T|A|M|E|S|Facts from code|Honest limit)\b", block):
                continue
            if re.match(r"- \*\*(?:I / cases|Checks)\b.*:\*\*$", block):
                continue
            if block.startswith("- **I / cases:"):
                continue
            if section_id == "8" and block.startswith("5."):
                block = "Establishes: " + block
            selected.append((number, block))
        for index, (number, block) in enumerate(selected, 1):
            result.append(
                candidate(
                    source("SEC", f"{section_id}-{index:02}", number, section, block),
                    areas=["SEC"],
                    polarity="negative",
                    status="establishes" if block.startswith("Establishes:") else "planned",
                )
            )

    for number, line in enumerate(text.splitlines(), 1):
        heading = re.match(r"#{2,3} (\d+(?:\.\d+)?)\.? (.+)", line)
        if heading:
            finish()
            blocks = []
            section_id = heading[1]
            section = line.lstrip("# ")
            continue
        if not section_id or not 2 <= int(section_id.split(".")[0]) <= 10:
            continue
        # Numbered cases nested under an I/cases bullet become separate records.
        if re.match(r"\s*\d+\. ", line) or line.startswith("- "):
            blocks.append((number, line.strip()))
        elif line.startswith("  ") and blocks:
            n, block = blocks[-1]
            blocks[-1] = (n, block + " " + line.strip())
        elif section_id in {"5.1", "6.6"} and line and not line.startswith("---"):
            # These two sections describe their cases in paragraphs, not lists.
            if not blocks:
                blocks.append((number, line))
            else:
                n, block = blocks[-1]
                blocks[-1] = (n, block + " " + line)
    finish()
    return result


def import_catalogs(directory: Path) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    criteria: list[dict[str, Any]] = []
    candidates: list[dict[str, Any]] = []
    for catalog, filename in FILES.items():
        text = (directory / filename).read_text()
        if catalog == "SEC":
            candidates.extend(security_cases(text))
            continue
        for line, section, header, values in tables(text):
            sid = values[0].strip("`*")
            if not ID.fullmatch(sid):
                continue
            record = dict(zip(header, values, strict=True))
            description = " | ".join(
                value for key, value in record.items() if key not in {"ID", "Id", "Cov"}
            )
            src = source(catalog, sid, line, section, description)
            src["fields"] = {key: value for key, value in record.items() if key != "Cov"}
            if catalog == "AC" and "Statement" in header:
                verify = record["Verify"]
                layers = sorted(set(LAYERS.findall(verify))) or ["BB"]
                oracles = sorted(set(ORACLES.findall(verify))) or ["SPEC"]
                criteria.append(
                    {
                        "id": sid,
                        "priority": record["Pri"],
                        "statement": record["Statement"],
                        "layer": layers,
                        "oracle": oracles,
                        "verify": verify,
                        "spec_reference": record["Src"],
                    }
                )
                src["description"] = record["Statement"]
                candidates.append(
                    candidate(
                        src,
                        criterion_ids=[sid],
                        areas=[sid.split("-")[0]],
                        layer=layers,
                        oracle=oracles,
                        provenance=sorted({PROVENANCE.get(o, "unknown") for o in oracles}),
                        kind="conformance"
                        if sid.startswith(("LIM-", "CMP-", "FAM-"))
                        else "behaviour",
                    )
                )
            elif catalog == "AC" and sid.startswith("J-"):
                refs = criterion_refs(record["Criteria exercised"])
                candidates.append(
                    candidate(src, criterion_ids=refs, areas=["JOURNEY"], layer=["E2E"])
                )
            elif catalog == "IO" and section.startswith("8."):
                tier = "push" if values[-1].startswith("P") else "nightly"
                candidates.append(
                    candidate(
                        src,
                        areas=[sid.split("-")[0]],
                        layer=["E2E"],
                        oracle=["MODEL"],
                        provenance=["model"],
                        tier=[tier],
                    )
                )
            elif catalog == "SC" and "Intent" in header:
                refs = criterion_refs(record["AC"])
                tier_code = record["LLM · when · tier"].split("·")[-1].strip()
                tier = {
                    "PR": "push",
                    "N": "nightly",
                    "W": "weekly",
                    "CHAOS": "chaos",
                    "LAB": "lab",
                }.get(tier_code, "")
                if not tier:
                    raise ValueError(f"{sid}: unknown scenario tier {tier_code}")
                candidates.append(
                    candidate(
                        src,
                        criterion_ids=refs,
                        areas=[sid.rsplit("-", 1)[0]],
                        layer=["E2E"],
                        tier=[tier],
                        kind="volume" if sid.startswith("LOAD-") else "behaviour",
                        status="establishes" if "establishes" in description.lower() else "planned",
                    )
                )
            elif catalog == "RB" and sid.startswith(
                ("L-", "S-", "C-", "U-", "B-", "F-", "H-", "P-")
            ):
                # L-* appears again in the target table; import only its scenario row.
                if sid.startswith("L-") and "Model and levels" not in header:
                    continue
                excluded = sid.startswith("P-")  # Coordinator amendment A.1, not a waiver.
                volume = sid.startswith(("L-", "S-"))
                candidates.append(
                    candidate(
                        src,
                        kind="volume" if volume else "behaviour",
                        areas=[sid.rsplit("-", 1)[0]],
                        layer=["LOAD" if volume else "CHAOS" if sid.startswith("C-") else "BB"],
                        status="excluded"
                        if excluded
                        else "establishes"
                        if sid.startswith("H-")
                        else "planned",
                        tier=["weekly" if sid.startswith(("U-", "B-", "S-", "F-")) else "nightly"],
                    )
                )
        if catalog == "IO":
            section = text.split("### 2.3 ", 1)[1].split("\n## 3.", 1)[0]
            for match in re.finditer(r"(?m)^(\d)\. (.+(?:\n  .+)*)", section):
                offset = text.index(section) + match.start()
                candidates.append(
                    candidate(
                        source(
                            "IO",
                            f"CH-{int(match[1]):02}",
                            text[:offset].count("\n") + 1,
                            "2.3 Cross-entry chains",
                            " ".join(match[2].split()),
                        ),
                        areas=["JOURNEY"],
                        layer=["E2E"],
                        oracle=["MODEL"],
                        provenance=["model"],
                    )
                )
        if catalog == "SC":
            for match in re.finditer(r"(?ms)^### (JRN-\d): (.+?)(?=\n### |\n## |\Z)", text):
                candidates.append(
                    candidate(
                        source(
                            "SC",
                            match[1],
                            text[: match.start()].count("\n") + 1,
                            match[1],
                            match[2].strip(),
                        ),
                        areas=["JOURNEY"],
                        layer=["E2E"],
                    )
                )
    for item in candidates:
        if "as implemented" in item["source"]["description"].lower():
            item["provenance"] = ["spec-as-implemented"]
        if item["source"]["id"] in {"IO:LS-25", "IO:LS-26"}:
            item["status"] = "establishes"
    known = {c["id"] for c in criteria}
    for row in candidates:
        unknown = set(row["criterion_ids"]) - known
        if unknown:
            raise ValueError(f"{row['source']['id']}: unknown criteria {sorted(unknown)}")
    return criteria, candidates


def deduplicate(
    criteria: list[dict[str, Any]],
    candidates: list[dict[str, Any]],
    config: dict[str, Any],
    previous: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Explicit reviewed equivalences override conservative normalized-text signatures."""
    if config.get("schema_version", VERSION) != VERSION:
        raise ValueError("unsupported dedup schema_version")
    by_source = {c["source"]["id"]: c for c in candidates}
    if len(by_source) != len(candidates):
        raise ValueError("duplicate catalog source id")
    for sid, amendment in config.get("amendments", {}).items():
        if sid not in by_source:
            raise ValueError(f"amendment names unknown source: {sid}")
        by_source[sid]["source"]["amendment"] = amendment
    grouped: dict[str, dict[str, Any]] = {}
    for group in config.get("groups", []):
        for sid in group["sources"]:
            if sid not in by_source or sid in grouped:
                raise ValueError(f"unknown or multiply grouped source: {sid}")
            if by_source[sid]["kind"] != group["kind"]:
                raise ValueError(f"cannot change evidence kind while grouping: {sid}")
            grouped[sid] = group
    buckets: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for item in candidates:
        sid = item["source"]["id"]
        group = grouped.get(sid)
        if group:
            item = {
                **item,
                "kind": group["kind"],
                "oracle": group["oracle"],
                "provenance": group["provenance"],
                "criterion_ids": sorted(
                    set(item["criterion_ids"]) | set(group.get("criterion_ids", []))
                ),
            }
            dimensions = {"behaviour": group["key"], "evidence_kind": group["kind"]}
        else:
            text = re.sub(
                r"\s+", " ", item["source"]["description"].replace("`", "").replace("**", "")
            ).strip()
            dimensions = {"behaviour": text, "evidence_kind": item["kind"]}
        item = {**item, "dimensions": dimensions}
        buckets[signature(dimensions, item["oracle"])].append(item)
    old_ids = {r["signature"]: r["id"] for r in (previous or {}).get("rows", [])}
    used = set(old_ids.values())
    next_ids = dict((previous or {}).get("next_ids", {"BHV": 1, "CNF": 1, "VOL": 1}))
    rows = []
    for sig, items in sorted(buckets.items()):
        prefix = {"behaviour": "BHV", "conformance": "CNF", "volume": "VOL"}[items[0]["kind"]]
        rid = old_ids.get(sig)
        if rid is None:
            index = next_ids[prefix]
            while f"{prefix}-{index:04}" in used:
                index += 1
            rid = f"{prefix}-{index:04}"
            next_ids[prefix] = index + 1
        used.add(rid)
        row = {
            "id": rid,
            "signature": sig,
            "dimensions": items[0]["dimensions"],
            "kind": items[0]["kind"],
            "owner": None,
            "sources": sorted([i["source"] for i in items], key=lambda s: s["id"]),
            "polarity": "negative"
            if all(i["polarity"] == "negative" for i in items)
            else "unspecified",
            "status": "excluded"
            if all(i["status"] == "excluded" for i in items)
            else "establishes"
            if any(i["status"] == "establishes" for i in items)
            else "planned",
        }
        for key in ("criterion_ids", "areas", "layer", "oracle", "provenance", "tier"):
            row[key] = sorted({value for i in items for value in i[key]})
        rows.append(row)
    data = {
        "schema_version": VERSION,
        "next_ids": next_ids,
        "criteria": sorted(criteria, key=lambda c: c["id"]),
        "rows": sorted(rows, key=lambda r: r["id"]),
    }
    validate(data)
    return data
