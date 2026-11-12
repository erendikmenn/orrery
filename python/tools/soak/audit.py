"""Join every acknowledged single-create body to the raw archive and public read.

The archive reader and merge are the independent Python oracle. No product SQL
merge, product digest, sampling or ID-only conservation can make this audit pass.
"""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import subprocess
import urllib.parse
import uuid
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from blake3 import blake3

from orrery_oracle.merge import merge
from orrery_oracle.model.archive import ArchiveRecord, read_segment
from orrery_oracle.model.events import Identity, make_event, timestamp_us

from .common import ROOT, acknowledged, request

# The Rust reference merge (`MergedRun::merge`), built by the runner as an example
# of orrery-core: a diagnostic third opinion beside the oracle and the live read.
MERGECHECK = ROOT / "target/debug/examples/mergecheck"
THIRD_OPINION_KEYS = (
    "name",
    "run_type",
    "dotted_order",
    "tags",
    "inputs",
    "outputs",
    "start_time",
    "end_time",
    "status",
)


def s3_get(
    port: int,
    path: str,
    params: dict[str, str] | None = None,
    *,
    method: str = "GET",
    content: bytes = b"",
) -> bytes:
    query = urllib.parse.urlencode(sorted((params or {}).items()), quote_via=urllib.parse.quote)
    date = datetime.now(UTC)
    stamp, day = date.strftime("%Y%m%dT%H%M%SZ"), date.strftime("%Y%m%d")
    digest = hashlib.sha256(content).hexdigest()
    host = f"127.0.0.1:{port}"
    canonical = (
        f"{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{digest}\n"
        f"x-amz-date:{stamp}\n\nhost;x-amz-content-sha256;x-amz-date\n{digest}"
    )
    scope = f"{day}/us-east-1/s3/aws4_request"
    signing = ("AWS4" + os.environ["AWS_SECRET_ACCESS_KEY"]).encode()
    for component in (day, "us-east-1", "s3", "aws4_request"):
        signing = hmac.new(signing, component.encode(), hashlib.sha256).digest()
    signature = hmac.new(
        signing,
        f"AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{hashlib.sha256(canonical.encode()).hexdigest()}".encode(),
        hashlib.sha256,
    ).hexdigest()
    status, _, body = request(
        port,
        path + ("?" + query if query else ""),
        method=method,
        body=content,
        headers={
            "x-amz-date": stamp,
            "x-amz-content-sha256": digest,
            "Authorization": (
                f"AWS4-HMAC-SHA256 Credential={os.environ['AWS_ACCESS_KEY_ID']}/{scope}, "
                f"SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}"
            ),
        },
        timeout=15,
    )
    if status != 200:
        raise ValueError("archive inventory or object unavailable")
    return body


def archives(port: int, workspace: str) -> list[ArchiveRecord]:
    uuid.UUID(workspace)
    keys: list[str] = []
    params = {"list-type": "2", "prefix": f"archive/v1/{workspace}/", "max-keys": "1000"}
    ns = "{http://s3.amazonaws.com/doc/2006-03-01/}"
    for _ in range(20):
        tree = ET.fromstring(s3_get(port, "/orrery-test", params))
        keys.extend(item.findtext(ns + "Key") or "" for item in tree.findall(ns + "Contents"))
        if tree.findtext(ns + "IsTruncated") != "true":
            break
        token = tree.findtext(ns + "NextContinuationToken")
        if not token:
            raise ValueError("truncated archive listing without continuation")
        params["continuation-token"] = token
    else:
        raise ValueError("archive exceeds bounded scenario inventory")

    def fetch(key: str) -> list[ArchiveRecord]:
        return list(read_segment(s3_get(port, "/orrery-test/" + key), key=key))

    records: list[ArchiveRecord] = []
    with ThreadPoolExecutor(max_workers=8) as pool:
        for segment in pool.map(fetch, keys):
            records.extend(segment)
            if len(records) > 20000:
                raise ValueError("chaos archive exceeds 20000 records")
    return records


def field_hash(value: Any) -> str:
    return (
        "json-blake3:"
        + blake3(
            json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
        ).hexdigest()
    )


def expected_fields(record: ArchiveRecord) -> dict[str, Any]:
    wire = json.loads(record.body)
    values = {
        name: wire[name]
        for name in ("name", "run_type", "dotted_order", "inputs", "outputs", "tags")
    }
    values["end_time"] = timestamp_us(wire["end_time"])
    identity = Identity(
        record.envelope.workspace_id,
        uuid.UUID(int=0),
        uuid.UUID(wire["trace_id"]),
        uuid.UUID(wire["id"]),
        timestamp_us(wire["start_time"]),
    )
    model = merge([make_event(identity, record.envelope, 0, "start", "langsmith", values)])
    return {
        **model.values,
        "id": wire["id"],
        "trace_id": wire["trace_id"],
        "start_time": identity.start_us,
        "status": model.derived["status"],
    }


def rust_event(record: ArchiveRecord) -> dict[str, Any]:
    """One single-create archive record as the input line of `mergecheck`."""
    wire = json.loads(record.body)
    envelope = record.envelope
    return {
        "workspace_id": str(envelope.workspace_id),
        "trace_id": wire["trace_id"],
        "run_id": wire["id"],
        "request_id": str(envelope.request_id),
        "index": 0,
        "seq": envelope.seq_base,
        "kind": "start",
        "start_time_us": timestamp_us(wire["start_time"]),
        "received_at_us": envelope.received_us,
        "fields": {
            **{name: wire.get(name) for name in ("name", "run_type", "dotted_order", "tags")},
            **{name: wire[name] for name in ("inputs", "outputs", "error") if name in wire},
            "end_time_us": timestamp_us(wire["end_time"]) if wire.get("end_time") else None,
        },
    }


def rust_merge(records: list[ArchiveRecord]) -> dict[str, dict[str, Any]]:
    """Merge every archived event of the given runs with `MergedRun::merge`."""
    lines = "".join(json.dumps(rust_event(record)) + "\n" for record in records)
    result = subprocess.run(
        [str(MERGECHECK)], input=lines, capture_output=True, text=True, timeout=300, check=False
    )
    if result.returncode:
        raise RuntimeError("mergecheck failed; output suppressed")
    merged = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
    return {row["run_id"]: row for row in merged}


def third_opinion(
    expected: dict[str, dict[str, Any]],
    live: dict[str, dict[str, Any]],
    records: list[ArchiveRecord],
) -> dict[str, Any]:
    """Compare oracle, live read and Rust merge per run and field (rule O1)."""
    rust = rust_merge(records)
    splits: list[dict[str, Any]] = []
    for run, model in expected.items():
        reference = rust.get(run)
        if reference is None:
            splits.append({"run": run, "reason": "absent from the Rust merge"})
            continue
        for key in THIRD_OPINION_KEYS:
            opinions = {
                "model": model.get(key),
                "rust": reference.get(key),
                "live": live.get(run, {}).get(key),
            }
            if not opinions["model"] == opinions["rust"] == opinions["live"]:
                splits.append({"run": run, "field": key, **opinions})
    return {
        "oracle": "orrery_core::run::MergedRun::merge (examples/mergecheck.rs)",
        "runs_compared": len(expected),
        "archived_events_merged": len(records),
        "splits": splits[:50],
        "split_count": len(splits),
    }


def audit_single(
    ledger: Path,
    records: list[ArchiveRecord],
    port: int,
    *,
    snapshots: dict[str, Any] | None = None,
    skew_us: int = 1000000,
) -> dict[str, Any]:
    """`skew_us` bounds receive times around the client's send and answer times
    (rule O9); a scenario that offsets orrery's clock widens it by that offset."""
    by_hash: dict[str, list[ArchiveRecord]] = {}
    for record in records:
        if record.protocol == "langsmith-run":
            by_hash.setdefault(blake3(record.body).hexdigest(), []).append(record)
    violations = []
    expected_by_run: dict[str, dict[str, Any]] = {}
    live_by_run: dict[str, dict[str, Any]] = {}
    rows = [json.loads(line) for line in ledger.read_text().splitlines()]
    acknowledged_count = sum(acknowledged(row["status"]) for row in rows)

    def check(row: dict[str, Any]) -> None:
        if row["protocol"] != "single" or len(row["ops"]) != 1:
            raise ValueError("audit requires unique single-create operations")
        if not acknowledged(row["status"]):
            return
        run = row["ops"][0]["run"]

        def finding(kind: str, *, req: str = row["req"], run_id: str = run, **details: Any) -> None:
            violations.append({"req": req, "run": run_id, "invariant": kind, **details})

        matches = by_hash.get(row["request_blake3"], [])
        if not matches:
            finding("I2", reason="acknowledged body absent from archive")
            return
        record = matches[0]
        record.envelope.validate_observation(
            row["sent_at_us"], row["completed_at_us"], skew_us=skew_us
        )
        wire = json.loads(record.body)
        if any(field_hash(wire.get(k)) != v for k, v in row["ops"][0]["fields"].items() if v):
            finding("ledger_archive_fields")
            return
        status, _, body = request(
            port, f"/api/v1/runs/{run}?trace_id={run}", authenticated=True, timeout=5
        )
        if status != 200:
            finding("I1", status=status)
            return
        actual = json.loads(body)
        if snapshots is not None:
            snapshots[run] = actual
        expected_by_run[run] = expected_fields(record)
        observed = live_by_run.setdefault(run, {})
        for key, expected in expected_by_run[run].items():
            value = actual.get(key)
            if key in ("inputs", "outputs"):
                value = value.get("value") if isinstance(value, dict) else None
            if key in ("start_time", "end_time") and value is not None:
                value = timestamp_us(value)
            observed[key] = value
            if value != expected:
                finding("I1", field=key, expected=expected, actual=value)

    with ThreadPoolExecutor(max_workers=8) as pool:
        list(pool.map(check, rows))
    if not acknowledged_count:
        violations.append({"invariant": "nonvacuity", "reason": "no acknowledged operations"})
    runs = set(expected_by_run)
    merged = third_opinion(
        expected_by_run,
        live_by_run,
        [
            record
            for record in records
            if record.protocol == "langsmith-run" and json.loads(record.body).get("id") in runs
        ],
    )
    return {
        "third_opinion": merged,
        "acknowledged_operations": acknowledged_count,
        "archive_records": len(records),
        "violations": violations,
        "oracle": "orrery_oracle.merge",
        "scope": "all single-create ledger operations; fields and raw body hash",
    }
