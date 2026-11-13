"""Bounded stdlib samplers and a known-run HTTP canary; no provider traffic."""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import shutil
import threading
import time
import urllib.parse
import uuid
import xml.etree.ElementTree as ET
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .common import ROLES, Stack, append_json, now_us, request


def file_blob_counts(stack: Stack) -> dict[str, Any]:
    """The same inventory for a file:// blob root, listed inside the ingest container."""
    listing = stack.command(
        [
            "docker",
            "exec",
            stack.container("ingest"),
            "find",
            "/var/lib/orrery/blobs",
            "-type",
            "f",
            "-printf",
            "%s %P\\n",
        ],
        timeout=30,
    )
    counts: dict[str, dict[str, int]] = {}
    for line in listing.splitlines():
        size, _, key = line.partition(" ")
        prefix = key.split("/")[0]
        if prefix not in ("archive", "payloads", "attachments", "examples"):
            prefix = "other"
        count = counts.setdefault(prefix, {"objects": 0, "bytes": 0})
        count["objects"] += 1
        count["bytes"] += int(size or 0)
    return {"prefixes": counts, "complete": True}


def blob_counts(port: int) -> dict[str, Any]:
    """SigV4 ListObjectsV2, bounded at 10,000 objects; report incomplete inventories."""
    counts: dict[str, dict[str, int]] = {}
    token = ""
    for _ in range(10):
        params = {"list-type": "2", "max-keys": "1000"}
        if token:
            params["continuation-token"] = token
        query = urllib.parse.urlencode(sorted(params.items()), quote_via=urllib.parse.quote)
        date = datetime.now(UTC)
        stamp, day = date.strftime("%Y%m%dT%H%M%SZ"), date.strftime("%Y%m%d")
        digest = hashlib.sha256(b"").hexdigest()
        host = f"127.0.0.1:{port}"
        canonical = (
            f"GET\n/orrery-test\n{query}\nhost:{host}\nx-amz-content-sha256:{digest}\n"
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
            f"/orrery-test?{query}",
            headers={
                "x-amz-date": stamp,
                "x-amz-content-sha256": digest,
                "Authorization": (
                    f"AWS4-HMAC-SHA256 Credential={os.environ['AWS_ACCESS_KEY_ID']}/{scope}, "
                    f"SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}"
                ),
            },
        )
        if status != 200:
            raise ValueError("blob inventory unavailable")
        tree = ET.fromstring(body)
        ns = "{http://s3.amazonaws.com/doc/2006-03-01/}"
        for item in tree.findall(ns + "Contents"):
            prefix = (item.findtext(ns + "Key") or "").split("/")[0]
            if prefix not in ("archive", "payloads", "attachments", "examples"):
                prefix = "other"
            count = counts.setdefault(prefix, {"objects": 0, "bytes": 0})
            count["objects"] += 1
            count["bytes"] += int(item.findtext(ns + "Size") or "0")
        token = tree.findtext(ns + "NextContinuationToken") or ""
        if not token:
            return {"prefixes": counts, "complete": True}
    return {"prefixes": counts, "complete": False}


def sample(stack: Stack, ports: dict[str, int], output: Path) -> dict[str, Any]:
    row: dict[str, Any] = {"at_us": now_us(), "errors": {}}
    for role in ROLES:
        try:
            identity = stack.container(role)
            proc = stack.command(["docker", "exec", identity, "cat", "/proc/1/status"], timeout=5)
            memory = re.search(r"^VmRSS:\s+(\d+) kB", proc, re.MULTILINE)
            stats = json.loads(
                stack.command(
                    [
                        "docker",
                        "stats",
                        "--no-stream",
                        "--format",
                        "{{json .}}",
                        identity,
                    ],
                    timeout=5,
                )
            )
            row[role] = {
                "rss_bytes": int(memory.group(1)) * 1024 if memory else None,
                "cpu_percent": float(stats["CPUPerc"].removesuffix("%")),
            }
            port = ports[
                {
                    "api": "ORRERY_HTTP_PORT",
                    "ingest": "ORRERY_INGEST_PORT",
                    "worker": "ORRERY_WORKER_PORT",
                }[role]
            ]
            if role == "ingest" and stack.env.get("ORRERY_INGEST_METRICS_PORT"):
                # A separate metrics listener (C-NET-04) takes /metrics off the main one.
                port = int(stack.env["ORRERY_INGEST_METRICS_PORT"])
            status, _, metrics = request(port, "/metrics")
            if status != 200:
                raise ValueError("metrics unavailable")
            filename = f"metrics/{row['at_us']}-{role}.prom"
            (output / filename).write_bytes(metrics)
            row[role]["metrics"] = filename
        except Exception as error:
            row["errors"][role] = type(error).__name__
    try:
        query = (
            "SELECT (SELECT count() FROM system.parts WHERE active) AS parts, "
            "(SELECT sum(bytes_on_disk) FROM system.parts WHERE active) AS part_bytes, "
            "(SELECT count() FROM system.merges) AS merges, "
            "(SELECT max(elapsed) FROM system.merges) AS longest_merge_seconds FORMAT JSON"
        )
        status, _, body = request(
            ports["ORRERY_CLICKHOUSE_HTTP_PORT"],
            "/?" + urllib.parse.urlencode({"readonly": "1", "query": query}),
            method="POST",
            headers={"X-ClickHouse-User": "orrery", "X-ClickHouse-Key": "orrery-dev"},
            timeout=1,
        )
        if status != 200:
            raise ValueError("ClickHouse sample unavailable")
        row["clickhouse"] = json.loads(body)["data"][0]
    except Exception as error:
        row["errors"]["clickhouse"] = type(error).__name__
    try:
        row["postgres"] = stack.postgres("""
            SELECT json_build_object(
              'connections', (SELECT count(*) FROM pg_stat_activity),
              'waiting_locks', (SELECT count(*) FROM pg_locks WHERE NOT granted),
              'queue_depth', (SELECT count(*) FROM jobs WHERE status IN ('queued','leased')),
              'tables', (SELECT json_agg(t) FROM (
                SELECT relname, n_live_tup, n_dead_tup, last_autovacuum,
                  pg_total_relation_size(relid) AS total_bytes,
                  n_dead_tup::float / greatest(n_live_tup+n_dead_tup,1) AS dead_tuple_ratio
                FROM pg_stat_user_tables ORDER BY relname) t))
        """)
    except Exception as error:
        row["errors"]["postgres"] = type(error).__name__
    try:
        row["blobs"] = (
            file_blob_counts(stack)
            if stack.env.get("ORRERY_CHAOS_FILE_BLOBS")
            else blob_counts(ports["ORRERY_S3_PORT"])
        )
    except Exception as error:
        row["errors"]["blobs"] = type(error).__name__
    row["free_disk_bytes"] = shutil.disk_usage(output).free
    row["completed_at_us"] = now_us()
    return row


def sampler(
    stack: Stack,
    ports: dict[str, int],
    output: Path,
    stop: threading.Event,
    interval: float,
    failed: threading.Event,
) -> None:
    try:
        while not stop.is_set():
            started = time.monotonic()
            row = sample(stack, ports, output)
            append_json(output / "samples.jsonl", row)
            if row["free_disk_bytes"] < 80 * 1024**3:
                failed.set()
                return
            stop.wait(max(0, interval - (time.monotonic() - started)))
    except Exception:
        failed.set()


def canary(ports: dict[str, int], run_id: str, sequence: int) -> dict[str, Any]:
    started = time.monotonic()
    timestamp = datetime.now(UTC)
    run = str(uuid.uuid5(uuid.NAMESPACE_URL, f"orrery-canary:{run_id}:{sequence}"))
    expected = {"canary": sequence}
    row: dict[str, Any] = {
        "at_us": now_us(),
        "run": run,
        "write_status": None,
        "read_status": None,
        "contract_ok": False,
        "readback_ok": None,
    }
    try:
        status, headers, _ = request(
            ports["ORRERY_INGEST_PORT"],
            "/langsmith/runs",
            method="POST",
            authenticated=True,
            timeout=40,
            headers={"Content-Type": "application/json"},
            body=json.dumps(
                {
                    "id": run,
                    "trace_id": run,
                    "dotted_order": timestamp.strftime("%Y%m%dT%H%M%S%fZ") + run,
                    "name": "campaign-canary",
                    "run_type": "chain",
                    "session_name": "default",
                    "start_time": timestamp.isoformat(),
                    "end_time": timestamp.isoformat(),
                    "inputs": expected,
                    "outputs": expected,
                }
            ).encode(),
        )
        row["write_status"] = status
        row["write_latency_ms"] = (time.monotonic() - started) * 1000
        row["retry_after"] = headers.get("retry-after", headers.get("Retry-After"))
        row["contract_ok"] = status == 202 or (
            status in (429, 503)
            and str(row["retry_after"]).isdigit()
            and int(row["retry_after"]) > 0
        )
        row["readback_ok"] = None
        if status == 202:
            status, _, body = request(
                ports["ORRERY_HTTP_PORT"],
                f"/api/v1/runs/{run}?trace_id={run}",
                authenticated=True,
                timeout=5,
            )
            row["read_status"] = status
            data = json.loads(body) if status == 200 else {}
            row["readback_ok"] = (
                data.get("id") == run
                and data.get("name") == "campaign-canary"
                and data.get("outputs", {}).get("value") == expected
            )
    except Exception as error:
        row["error"] = type(error).__name__
        if row["write_status"] == 202:
            row["readback_ok"] = False
    row["latency_ms"] = (time.monotonic() - started) * 1000
    row["completed_at_us"] = now_us()
    return row


def canaries(
    ports: dict[str, int],
    run_id: str,
    output: Path,
    stop: threading.Event,
    interval: float,
    failed: threading.Event,
    paused: threading.Event | None = None,
) -> None:
    """Writes a canary every `interval`; none while `paused` is set (a scenario
    that needs the only write in flight, such as an armed failpoint)."""
    sequence = 0
    try:
        while not stop.is_set():
            started = time.monotonic()
            if paused is not None and paused.is_set():
                stop.wait(0.2)
                continue
            append_json(output / "canaries.jsonl", canary(ports, run_id, sequence))
            sequence += 1
            stop.wait(max(0, interval - (time.monotonic() - started)))
    except Exception:
        failed.set()


def info_probe(
    ports: dict[str, int],
    output: Path,
    stop: threading.Event,
    interval: float,
    failed: threading.Event,
) -> None:
    """Exercise the store-independent capability route throughout each outage."""
    try:
        while not stop.is_set():
            row: dict[str, Any] = {"at_us": now_us(), "status": None}
            try:
                row["status"] = request(ports["ORRERY_INGEST_PORT"], "/langsmith/info")[0]
            except Exception as error:
                row["transport_error"] = type(error).__name__
                if isinstance(error, OSError):
                    row["errno"] = error.errno
            append_json(output / "info.jsonl", row)
            stop.wait(interval)
    except Exception:
        failed.set()


def diagnostic_markers(logs: str) -> dict[str, int]:
    """Retain only counts of fixed diagnostic strings, never arbitrary log values."""
    return {
        marker: logs.count(marker)
        for marker in (
            "Postgres error:",
            "Postgres unavailable:",
            "SSLRequest",
            "the database system is starting up",
            "the database system is not yet accepting connections",
            "the database system is in recovery mode",
            "the database system is shutting down",
            "terminating connection due to administrator command",
            "57P03",
            "57P01",
            "storage error:",
            "ClickHouse rejected the request",
            "ClickHouse client error",
        )
    } | {
        # Only the numeric code of "ClickHouse error <code> (<NAME>)" is kept.
        f"ClickHouse error {code}": logs.count(f"ClickHouse error {code} ")
        for code in sorted(set(re.findall(r"ClickHouse error (\d{1,4}) ", logs)))
    }
