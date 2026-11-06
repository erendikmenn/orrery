"""Disposable N-1 runtime and quiesced restore drills; synthetic data only."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import time
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

from .audit import archives, audit_single, s3_get
from .common import (
    ROLES,
    ROOT,
    Stack,
    StepError,
    acknowledged,
    failure_reason,
    request,
    step_name,
    write_json,
)


def snapshot(port: int, runs: list[str]) -> dict[str, Any]:
    def read(run: str) -> tuple[str, Any]:
        status, _, body = request(
            port, f"/api/v1/runs/{run}?trace_id={run}", authenticated=True, timeout=10
        )
        if status != 200:
            raise StepError("snapshot", None, f"run read answered {status}")
        return run, json.loads(body)

    with ThreadPoolExecutor(max_workers=8) as pool:
        rows = dict(pool.map(read, sorted(runs)))
    if not rows:
        raise ValueError("empty restore snapshot")
    return rows


def digest(rows: dict[str, Any]) -> str:
    return hashlib.sha256(
        json.dumps(rows, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def ch(stack: Stack, sql: str) -> str:
    return stack.call(
        "exec",
        "-T",
        "clickhouse",
        "clickhouse-client",
        "--user",
        "orrery",
        "--password",
        "orrery-dev",
        "--query",
        sql,
        timeout=180,
        step="clickhouse " + sql.split()[0].lower(),
    )


def binary_command(stack: Stack, args: list[str], path: Path, *, restore: bool = False) -> None:
    name = step_name(args)
    with path.open("rb" if restore else "wb") as handle:
        try:
            result = subprocess.run(
                args,
                env=stack.env,
                cwd=ROOT,
                stdin=handle if restore else subprocess.DEVNULL,
                stdout=subprocess.DEVNULL if restore else handle,
                stderr=subprocess.PIPE,
                check=False,
                timeout=180,
            )
        except subprocess.TimeoutExpired:
            raise StepError(name, None, "timed out after 180 s") from None
    if result.returncode:
        reason = failure_reason(result.returncode, result.stderr.decode(errors="replace"))
        raise StepError(name, result.returncode, reason)


def metadata_digest(stack: Stack) -> dict[str, Any]:
    """Digest exact row JSON strings, preserving SQL numeric spelling."""
    tables = stack.postgres(
        "SELECT json_agg(tablename ORDER BY tablename) FROM pg_tables WHERE schemaname='public'"
    )
    result = {}
    for table in tables:
        if not re.fullmatch(r"[a-z_][a-z0-9_]*", table):
            raise ValueError("unexpected metadata table identifier")
        rows = stack.postgres(
            "SELECT coalesce(json_agg(row_to_json(t)::text ORDER BY row_to_json(t)::text), "
            f"'[]'::json) FROM \"{table}\" t"
        )
        result[table] = {
            "rows": len(rows),
            "sha256": hashlib.sha256(json.dumps(rows, separators=(",", ":")).encode()).hexdigest(),
        }
    return result


def event_digest(stack: Stack) -> dict[str, Any]:
    result = {}
    database = stack.env["ORRERY_TEST_DATABASE"]
    for table in ("run_events", "feedback_v2", "run_attachments"):
        rows = sorted(
            ch(stack, f"SELECT * FROM {database}.{table} FORMAT JSONEachRow").splitlines()
        )
        result[table] = {
            "rows": len(rows),
            "sha256": hashlib.sha256(json.dumps(rows, separators=(",", ":")).encode()).hexdigest(),
        }
    return result


def backup_restore(stack: Stack, ports: dict[str, int], output: Path) -> dict[str, Any]:
    database = stack.env["ORRERY_TEST_DATABASE"]
    stack.call("stop", *ROLES)
    metadata_before = metadata_digest(stack)
    events_before = event_digest(stack)
    backup = output / "backup"
    backup.mkdir()
    binary_command(
        stack,
        [*stack.compose, "exec", "-T", "postgres", "pg_dump", "-U", "orrery", "-Fc", database],
        backup / "postgres.dump",
    )
    destination = "S3('http://s3:8333/orrery-test/backup/ch/', 'orrery', 'orrery-dev-secret')"
    ch(stack, f"BACKUP DATABASE {database} TO {destination}")
    params = {"list-type": "2", "max-keys": "1000"}
    objects = []
    ns = "{http://s3.amazonaws.com/doc/2006-03-01/}"
    for _ in range(100):
        tree = ET.fromstring(s3_get(ports["ORRERY_S3_PORT"], "/orrery-test", params))
        for item in tree.findall(ns + "Contents"):
            key = item.findtext(ns + "Key") or ""
            path = backup / "blobs" / key
            if not path.resolve().is_relative_to((backup / "blobs").resolve()):
                raise ValueError("unsafe backup object key")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(s3_get(ports["ORRERY_S3_PORT"], "/orrery-test/" + key))
            objects.append(key)
        if tree.findtext(ns + "IsTruncated") != "true":
            break
        params["continuation-token"] = tree.findtext(ns + "NextContinuationToken") or ""
    else:
        raise ValueError("backup listing incomplete")
    before = {service: stack.container(service) for service in ("postgres", "clickhouse", "s3")}
    stack.call("down", "--volumes", "--remove-orphans")
    stack.assert_empty()
    started = time.monotonic()
    stack.call("up", "-d", "--wait", "clickhouse", "postgres", "s3", timeout=180)
    timing = {"fresh_stores_seconds": time.monotonic() - started}
    start = time.monotonic()
    for key in objects:
        content = (backup / "blobs" / key).read_bytes()
        s3_get(ports["ORRERY_S3_PORT"], "/orrery-test/" + key, method="PUT", content=content)
        restored = s3_get(ports["ORRERY_S3_PORT"], "/orrery-test/" + key)
        if hashlib.sha256(content).digest() != hashlib.sha256(restored).digest():
            raise ValueError("blob restore digest mismatch")
    timing["blob_restore_seconds"] = time.monotonic() - start
    start = time.monotonic()
    binary_command(
        stack,
        [
            *stack.compose,
            "exec",
            "-T",
            "postgres",
            "pg_restore",
            "-U",
            "orrery",
            "--exit-on-error",
            "-d",
            database,
        ],
        backup / "postgres.dump",
        restore=True,
    )
    timing["postgres_restore_seconds"] = time.monotonic() - start
    start = time.monotonic()
    ch(stack, f"RESTORE DATABASE {database} FROM {destination}")
    timing["clickhouse_restore_seconds"] = time.monotonic() - start
    metadata_after = metadata_digest(stack)
    events_after = event_digest(stack)
    stack.call("up", "-d", "clickhouse-proxy", "postgres-proxy", "s3-proxy", *ROLES)
    after = {service: stack.container(service) for service in before}
    if any(before[name] == after[name] for name in before):
        raise ValueError("restore did not create fresh containers")
    return {
        "metadata_before": metadata_before,
        "metadata_after": metadata_after,
        "metadata_digest_equal": metadata_before == metadata_after,
        "events_before": events_before,
        "events_after": events_after,
        "events_digest_equal": events_before == events_after,
        "timings": timing,
        "restored_blob_objects": len(objects),
        "fresh_container_ids": after,
        "restore_started_monotonic": started,
    }


def run_drill(
    name: str,
    stack: Stack,
    ports: dict[str, int],
    output: Path,
    runs: list[str],
    *,
    before: dict[str, Any] | None = None,
) -> dict[str, Any]:
    # Import at call time to avoid the runner/drill dependency cycle.
    from .run import wait_ready

    if before is None:
        before = snapshot(ports["ORRERY_HTTP_PORT"], runs)
    if set(before) != set(runs):
        raise StepError("snapshot", None, "baseline misses acknowledged runs")
    write_json(output / "snapshot-before.json", before)
    result: dict[str, Any] = {
        "scenario": name,
        "before_sha256": digest(before),
        "fixture_runs": len(runs),
        "scope": "small synthetic single-create fixture",
    }
    if name in ("U-01", "U-02"):
        stack.call("stop", *ROLES)
        stack.env["ORRERY_TEST_IMAGE"] = stack.env["ORRERY_CURRENT_IMAGE"]
        stack.call("run", "--rm", "--no-deps", "api", "migrate")
        stack.call("up", "-d", *ROLES)
        wait_ready(ports, 90)
        if name == "U-02":
            result["new_load"] = json.loads(
                stack.command(
                    [
                        str(output.parents[1] / "debug/orrery-loadgen"),
                        "--endpoint",
                        f"http://127.0.0.1:{ports['ORRERY_INGEST_PORT']}",
                        "--kind",
                        "single",
                        "--requests",
                        "25",
                        "--rate",
                        "5",
                        "--seed",
                        "987654321",
                        "--project",
                        "default",
                        "--ledger",
                        str(output / "new-ledger.jsonl"),
                    ],
                    timeout=120,
                )
            )
            rows = [
                json.loads(line) for line in (output / "new-ledger.jsonl").read_text().splitlines()
            ]
            accepted = [
                op["run"] for row in rows if acknowledged(row["status"]) for op in row["ops"]
            ]
            result["new_audit"] = audit_single(
                output / "new-ledger.jsonl",
                archives(ports["ORRERY_S3_PORT"], stack.env["ORRERY_WORKSPACE"]),
                ports["ORRERY_HTTP_PORT"],
            )
            # Separate artifact folder preserves the outer old->new snapshots.
            nested = output / "replay"
            nested.mkdir()
            result["combined_replay"] = run_drill("B-03", stack, ports, nested, runs + accepted)
    elif name == "B-01":
        result.update(backup_restore(stack, ports, output))
    elif name == "B-03":
        stack.call("stop", *ROLES)
        ch(stack, f"DROP DATABASE {stack.env['ORRERY_TEST_DATABASE']}")
        stack.call("run", "--rm", "--no-deps", "api", "migrate")
        started = time.monotonic()
        result["replay"] = json.loads(
            stack.call("run", "--rm", "--no-deps", "api", "replay", timeout=300)
        )
        result["replay_seconds"] = time.monotonic() - started
        stack.call("up", "-d", *ROLES)
    elif name == "U-06":
        original = stack.env["ORRERY_TEST_IMAGE"]
        stack.env["ORRERY_TEST_IMAGE"] = "orrery-campaign-backend:82c9724"
        try:
            result["old_image_id"] = stack.command(
                [
                    "docker",
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}}",
                    stack.env["ORRERY_TEST_IMAGE"],
                ]
            ).strip()
            migration = subprocess.run(
                [*stack.compose, "run", "--rm", "--no-deps", "api", "migrate"],
                cwd=ROOT,
                env=stack.env,
                capture_output=True,
                timeout=180,
                check=False,
            )
            diagnostic = (migration.stdout + migration.stderr).lower()
            refused = (
                migration.returncode != 0
                and b"migration" in diagnostic
                and any(
                    marker in diagnostic for marker in (b"not know", b"missing", b"newer schema")
                )
            )
            if migration.returncode and not refused:
                raise StepError(
                    "old-image migrate", migration.returncode, "unclassified migration failure"
                )
            result["old_migration_refused"] = refused
            result["migration_exit_code"] = migration.returncode
        finally:
            stack.env["ORRERY_TEST_IMAGE"] = original
    elif name == "U-05":
        seconds = int(stack.env.get("ORRERY_ROLLING_SECONDS", "30"))
        rate = int(stack.env.get("ORRERY_ROLLING_RATE", "5"))
        original = stack.env["ORRERY_TEST_IMAGE"]
        result["old_image_id"] = stack.command(
            ["docker", "image", "inspect", "--format", "{{.Id}}", "orrery-campaign-backend:82c9724"]
        ).strip()
        stack.env["ORRERY_TEST_IMAGE"] = result["old_image_id"]
        stack.call("up", "-d", "--no-deps", "ingest")
        stack.env["ORRERY_TEST_IMAGE"] = original
        wait_ready(ports, 60)
        # Preserve the old-ingest/new-api snapshot, then exercise new writes.
        load = json.loads(
            stack.command(
                [
                    str(output.parents[1] / "debug/orrery-loadgen"),
                    "--endpoint",
                    f"http://127.0.0.1:{ports['ORRERY_INGEST_PORT']}",
                    "--kind",
                    "single",
                    "--requests",
                    str(seconds * rate),
                    "--rate",
                    str(rate),
                    "--seed",
                    "987654321",
                    "--project",
                    "default",
                    "--ledger",
                    str(output / "rolling-ledger.jsonl"),
                ],
                timeout=seconds + 90,
            )
        )
        result["rolling_load"] = load
        rows = [
            json.loads(line) for line in (output / "rolling-ledger.jsonl").read_text().splitlines()
        ]
        accepted = [op["run"] for row in rows if acknowledged(row["status"]) for op in row["ops"]]
        result["rolling_read_count"] = len(snapshot(ports["ORRERY_HTTP_PORT"], accepted))
        result["rolling_audit"] = audit_single(
            output / "rolling-ledger.jsonl",
            archives(ports["ORRERY_S3_PORT"], stack.env["ORRERY_WORKSPACE"]),
            ports["ORRERY_HTTP_PORT"],
        )
        result["rolling_window_s"] = seconds
        result["full_30_minute_gate"] = seconds >= 1800
        stack.call("up", "-d", "--no-deps", "ingest")
    else:
        raise ValueError("unsupported drill")
    wait_ready(ports, 90)
    if "restore_started_monotonic" in result:
        result["rto_seconds"] = time.monotonic() - result.pop("restore_started_monotonic")
    after = snapshot(ports["ORRERY_HTTP_PORT"], runs)
    write_json(output / "snapshot-after.json", after)
    result["after_sha256"] = digest(after)
    result["digest_equal"] = before == after
    return result
