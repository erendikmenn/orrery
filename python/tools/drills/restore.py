"""Backup and restore drills B-01 to B-09 (RB 5.2) and store upgrades (U-08).

All data is synthetic. Volume drills recreate the lane's own containers and volumes
(`docker compose down --volumes` of this lane's project only), so a backup is first
copied out of the containers into the drill's output directory. RTO is measured
from the start of the restore to a ready server.
"""

from __future__ import annotations

import hashlib
import http.server
import json
import shutil
import subprocess
import threading
import time
import uuid
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any

from . import corpus
from .context import Context
from .lane import ROOT, base_env
from .orrery import Binary, Deployment, Process, request
from .s3 import s3_request
from .snapshot import diff, stable_snapshot
from .upgrade import _compare, _rows, _verdict, _write

NS = "{http://s3.amazonaws.com/doc/2006-03-01/}"


def _s3(
    ctx: Context,
    path: str,
    params: dict[str, str] | None = None,
    *,
    method: str = "GET",
    content: bytes = b"",
) -> bytes:
    settings = ctx.lane.settings
    return s3_request(
        ctx.lane.port("ORRERY_S3_PORT"),
        path,
        params,
        method=method,
        content=content,
        access_key=settings.get("ORRERY_S3_ACCESS_KEY_ID", "orrery"),
        secret_key=settings.get("ORRERY_S3_SECRET_ACCESS_KEY", "orrery-dev-secret"),
    )


def s3_keys(ctx: Context, prefix: str) -> list[str]:
    keys: list[str] = []
    params = {"list-type": "2", "prefix": prefix, "max-keys": "1000"}
    for _ in range(100_000):
        tree = ET.fromstring(_s3(ctx, f"/{ctx.stores.bucket}", params))
        keys += [item.findtext(NS + "Key") or "" for item in tree.findall(NS + "Contents")]
        if tree.findtext(NS + "IsTruncated") != "true":
            return keys
        params["continuation-token"] = tree.findtext(NS + "NextContinuationToken") or ""
    raise RuntimeError("listing did not end")


def copy_out(ctx: Context, prefix: str, target: Path) -> dict[str, Any]:
    """Every object under `prefix` into `target`, keyed by its path below `prefix`."""
    count = size = 0
    for key in s3_keys(ctx, prefix):
        body = _s3(ctx, f"/{ctx.stores.bucket}/{key}")
        path = target / key[len(prefix) :].lstrip("/")
        if not path.resolve().is_relative_to(target.resolve()):
            raise ValueError("unsafe object key")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
        count, size = count + 1, size + len(body)
    return {"objects": count, "bytes": size}


def copy_in(ctx: Context, source: Path, prefix: str) -> dict[str, Any]:
    count = size = 0
    for path in sorted(p for p in source.rglob("*") if p.is_file()):
        key = (prefix.rstrip("/") + "/" if prefix else "") + str(path.relative_to(source))
        body = path.read_bytes()
        _s3(ctx, f"/{ctx.stores.bucket}/{key}", method="PUT", content=body)
        if (
            hashlib.sha256(_s3(ctx, f"/{ctx.stores.bucket}/{key}")).digest()
            != hashlib.sha256(body).digest()
        ):
            raise ValueError("restored object differs")
        count, size = count + 1, size + len(body)
    return {"objects": count, "bytes": size}


def tree_digest(root: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        digest.update(str(path.relative_to(root)).encode() + b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def pg_dump(ctx: Context, database: str, path: Path) -> float:
    path.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    result = ctx.stores.compose(
        "exec", "-T", "postgres", "pg_dump", "-U", ctx.stores.user, "-Fc", database, timeout=3600
    )
    path.write_bytes(result.stdout)
    return time.monotonic() - started


def pg_restore(ctx: Context, database: str, path: Path) -> float:
    started = time.monotonic()
    ctx.stores.create_pg(database)
    ctx.stores.compose(
        "exec",
        "-T",
        "postgres",
        "pg_restore",
        "-U",
        ctx.stores.user,
        "--exit-on-error",
        "-d",
        database,
        stdin=path.read_bytes(),
        timeout=3600,
    )
    return time.monotonic() - started


def ch_s3(ctx: Context, prefix: str) -> str:
    key = ctx.lane.settings.get("ORRERY_S3_ACCESS_KEY_ID", "orrery")
    secret = ctx.lane.settings.get("ORRERY_S3_SECRET_ACCESS_KEY", "orrery-dev-secret")
    return f"S3('http://s3:8333/{ctx.stores.bucket}/{prefix}/', '{key}', '{secret}')"


def blob_reads(port: int, snap: dict[str, Any]) -> dict[str, Any]:
    """Full offloaded payloads and attachment bytes of every run detail in `snap`."""
    reads: dict[str, Any] = {}
    for path, entry in snap.items():
        if not path.startswith("/api/v1/runs/") or entry["status"] != 200:
            continue
        detail = entry["body"]
        run, trace = detail["id"], detail.get("trace_id")
        for field, value in detail.items():
            if isinstance(value, dict) and value.get("offloaded") is True:
                status, body = request(
                    port, f"/api/v1/runs/{run}/payloads/{field}?trace_id={trace}"
                )
                reads[f"{run}:{field}"] = {
                    "status": status,
                    "sha256": hashlib.sha256(json.dumps(body, sort_keys=True).encode()).hexdigest(),
                }
        attachments = detail.get("attachments") or []
        names = [a.get("name") if isinstance(a, dict) else a for a in attachments]
        for name in names:
            status, body = _raw(port, f"/api/v1/runs/{run}/attachments/{name}?trace_id={trace}")
            reads[f"{run}:attachment:{name}"] = {
                "status": status,
                "sha256": hashlib.sha256(body).hexdigest(),
            }
    return reads


def _raw(port: int, path: str) -> tuple[int, bytes]:
    import http.client

    for _ in range(3):
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        connection.request("GET", path)
        response = connection.getresponse()
        body = response.read()
        connection.close()
        if response.status in (301, 302, 303, 307) and response.getheader("Location"):
            location = response.getheader("Location") or ""
            path = location.split(f"127.0.0.1:{port}", 1)[-1] if "://" in location else location
            continue
        return response.status, body
    return 310, b""


def quiesced(ctx: Context) -> dict[str, Any]:
    """B-01: stop, dump all three stores, restore onto fresh containers, compare."""
    cur = ctx.current
    dep = ctx.deployment(blob="s3")
    prefix = dep.blob_url.split("/", 3)[3]
    server = ctx.start(dep, cur, "live")
    result: dict[str, Any] = {"corpus": _write(ctx, server, "b01")}
    s0 = stable_snapshot(server.port)
    blobs0 = blob_reads(server.port, s0)
    server.stop()
    ctx.processes.remove(server)
    rows0 = _rows(ctx, dep)
    backup = ctx.out / "backup"
    timings: dict[str, float] = {"pg_dump": pg_dump(ctx, dep.pg_database, backup / "pg.dump")}
    started = time.monotonic()
    ctx.stores.ch(f"BACKUP DATABASE {dep.ch_database} TO {ch_s3(ctx, 'backups/b01')}")
    timings["ch_backup"] = time.monotonic() - started
    started = time.monotonic()
    result["blob_copy"] = copy_out(ctx, prefix, backup / "blobs")
    result["ch_backup_copy"] = copy_out(ctx, "backups/b01", backup / "ch")
    timings["copy_out"] = time.monotonic() - started
    containers = {s: ctx.stores.container(s) for s in ("postgres", "clickhouse", "s3")}
    ctx.stores.down(volumes=True)
    restore_started = time.monotonic()
    timings["fresh_stores"] = ctx.stores.up()
    started = time.monotonic()
    result["blob_restore"] = copy_in(ctx, backup / "blobs", prefix)
    copy_in(ctx, backup / "ch", "backups/b01")
    timings["blob_restore"] = time.monotonic() - started
    timings["pg_restore"] = pg_restore(ctx, dep.pg_database, backup / "pg.dump")
    started = time.monotonic()
    ctx.stores.ch(f"RESTORE DATABASE {dep.ch_database} FROM {ch_s3(ctx, 'backups/b01')}")
    timings["ch_restore"] = time.monotonic() - started
    restored = ctx.start(dep, cur, "restored", migrate=False)
    result["rto_seconds"] = round(time.monotonic() - restore_started, 3)
    s1 = stable_snapshot(restored.port)
    blobs1 = blob_reads(restored.port, s1)
    restored.stop()
    ctx.processes.remove(restored)
    rows1 = _rows(ctx, dep, rows0)
    result.update(
        timings={k: round(v, 3) for k, v in timings.items()},
        api_diff=diff(s0, s1),
        rows=_compare(ctx, rows0, rows1),
        blob_reads=len(blobs0),
        fresh_containers={s: ctx.stores.container(s) != c for s, c in containers.items()},
    )
    return _verdict(
        result,
        {
            "corpus_written": not result["corpus"]["failed_steps"],
            "fresh_containers": all(result["fresh_containers"].values()),
            "read_backs_equal": result["api_diff"]["equal"],
            "blob_reads_equal": blobs0 == blobs1 and bool(blobs0),
            "rows_equal": result["rows"]["pg"]["equal"] and result["rows"]["ch"]["equal"],
        },
    )


def live(ctx: Context) -> dict[str, Any]:
    """B-02: backups under load (Postgres, ClickHouse, then the blob store), restore,
    replay the archive into fresh tables; every write acknowledged before the
    Postgres backup is back with its values."""
    cur = ctx.current
    dep = ctx.deployment(blob="s3")
    dep.blob_url = f"s3://{ctx.stores.bucket}"
    server = ctx.start(dep, cur, "live")
    result: dict[str, Any] = {"corpus": _write(ctx, server, "b02")}
    rate, seconds = ctx.options["rolling_rate"], 60
    ledger = ctx.out / "ledger-load.jsonl"
    load = subprocess.Popen(
        [
            str(ROOT / "target/debug/orrery-loadgen"),
            "--endpoint",
            server.endpoint,
            "--kind",
            "single",
            "--seed",
            str(ctx.options["seed"]),
            "--requests",
            str(rate * seconds),
            "--rate",
            str(rate),
            "--concurrency",
            "8",
            "--project",
            "b02-load",
            "--ledger",
            str(ledger),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    time.sleep(15)
    backup = ctx.out / "backup"
    marks: dict[str, float] = {"pg_backup_start": time.time()}
    pg_dump(ctx, dep.pg_database, backup / "pg.dump")
    marks["ch_backup_start"] = time.time()
    ctx.stores.ch(f"BACKUP DATABASE {dep.ch_database} TO {ch_s3(ctx, 'backups/b02')}")
    marks["blob_copy_start"] = time.time()
    result["ch_backup_copy"] = copy_out(ctx, "backups/b02", backup / "ch")
    result["blob_copy"] = copy_out(ctx, "archive/", backup / "blobs/archive")
    copy_out(ctx, "payloads/", backup / "blobs/payloads")
    copy_out(ctx, "attachments/", backup / "blobs/attachments")
    marks["blob_copy_end"] = time.time()
    result["load"] = json.loads(load.communicate(timeout=seconds + 300)[0] or "{}")
    acknowledged = _acknowledged(ledger)
    live_reads = {
        run: request(server.port, f"/api/v1/runs/{run}?trace_id={run}") for run, _ in acknowledged
    }
    server.stop()
    ctx.processes.remove(server)
    ctx.stores.down(volumes=True)
    restore_started = time.monotonic()
    ctx.stores.up()
    copy_in(ctx, backup / "blobs", "")
    copy_in(ctx, backup / "ch", "backups/b02")
    pg_restore(ctx, dep.pg_database, backup / "pg.dump")
    ctx.stores.ch(f"RESTORE DATABASE {dep.ch_database} FROM {ch_s3(ctx, 'backups/b02')}")
    replay = Deployment(
        ctx.stores,
        dep.pg_database,
        ctx.ch_database(),
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    started = time.monotonic()
    code, _ = ctx.run(replay, cur, "replay", "replay")
    result["replay"] = {"exit": code, "seconds": round(time.monotonic() - started, 3)}
    restored = ctx.start(replay, cur, "restored", migrate=False)
    result["rto_seconds"] = round(time.monotonic() - restore_started, 3)
    groups: dict[str, list[str]] = {"before_pg_backup": [], "during_backups": [], "after": []}
    lost: dict[str, list[str]] = {k: [] for k in groups}
    changed: list[str] = []
    for run, at in acknowledged:
        group = (
            "before_pg_backup"
            if at < marks["pg_backup_start"]
            else "during_backups"
            if at < marks["blob_copy_start"]
            else "after"
        )
        groups[group].append(run)
        status, body = request(restored.port, f"/api/v1/runs/{run}?trace_id={run}")
        if status != 200:
            lost[group].append(run)
        elif live_reads[run][0] == 200 and body != live_reads[run][1]:
            changed.append(run)
    result.update(
        marks=marks,
        acknowledged={k: len(v) for k, v in groups.items()},
        missing={k: len(v) for k, v in lost.items()},
        missing_sample={k: v[:5] for k, v in lost.items()},
        changed=len(changed),
        changed_sample=changed[:5],
    )
    return _verdict(
        result,
        {
            "load_acknowledged": bool(acknowledged),
            "replay": code == 0,
            "acknowledged_before_backup_restored": not lost["before_pg_backup"],
            "acknowledged_before_blob_copy_restored": not lost["during_backups"],
            "restored_values_equal": not changed,
        },
    )


def _acknowledged(ledger: Path) -> list[tuple[str, float]]:
    rows = []
    for line in ledger.read_text().splitlines():
        row = json.loads(line)
        if row.get("status") in (200, 201, 202):
            at = (row.get("completed_at_us") or row.get("sent_at_us") or 0) / 1e6
            rows += [(op["run"], at) for op in row.get("ops", [])]
    return rows


def rebuild(ctx: Context) -> dict[str, Any]:
    """B-03: the trace store rebuilt from the archive alone, at `--events` creates."""
    cur = ctx.current
    dep = ctx.deployment()
    server = ctx.start(dep, cur, "live")
    events = ctx.options["events"]
    started = time.monotonic()
    load = corpus.loadgen(server.endpoint, "b03", events, ctx.out / "ledger-b03.jsonl")
    ingest_seconds = time.monotonic() - started
    s0 = stable_snapshot(server.port, run_details=500, timeout=900)
    server.stop()
    ctx.processes.remove(server)
    fresh = ctx.ch_database()
    rebuilt = Deployment(
        ctx.stores,
        dep.pg_database,
        fresh,
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    started = time.monotonic()
    code, out = ctx.run(rebuilt, cur, "replay", "replay", timeout=6 * 3600)
    replay_seconds = time.monotonic() - started
    summary = json.loads(out) if code == 0 else None
    restored = ctx.start(rebuilt, cur, "rebuilt", migrate=False)
    s1 = stable_snapshot(restored.port, run_details=500, timeout=900)
    records = sum(w.get("records", 0) for w in (summary or {}).get("workspaces", {}).values())
    result = {
        "events": events,
        "load": load,
        "ingest_seconds": round(ingest_seconds, 3),
        "replay_exit": code,
        "replay_seconds": round(replay_seconds, 3),
        "replayed_records": records,
        "records_per_second": round(records / replay_seconds, 1) if replay_seconds else None,
        "api_diff": diff(s0, s1),
        "scale_note": "plan: 1, 10 and 100 million events; run here at --events",
    }
    return _verdict(
        result,
        {
            "replay": code == 0,
            "read_backs_equal": result["api_diff"]["equal"],
            "all_acknowledged": load.get("http_successes") == events,
        },
    )


def older_postgres(ctx: Context) -> dict[str, Any]:
    """B-04: Postgres restored from before the newest writes; the archive replayed."""
    cur = ctx.current
    dep = ctx.deployment()
    server = ctx.start(dep, cur, "live")
    result: dict[str, Any] = {"corpus": _write(ctx, server, "before")}
    s_backup = stable_snapshot(server.port)
    dump = ctx.out / "backup/pg.dump"
    pg_dump(ctx, dep.pg_database, dump)
    # "The hour" after the backup: a new project's runs, a key, a dataset, feedback.
    after = corpus.sdk_traces(server.endpoint, "after")
    data = corpus.datasets(server.endpoint, "after")
    code, key_out = ctx.run(
        dep,
        cur,
        "key",
        "admin",
        "create-api-key",
        "--workspace",
        _workspace(ctx, dep),
        "--name",
        "after-backup",
    )
    key = json.loads(key_out)["key"] if code == 0 else None
    s_live = stable_snapshot(server.port)
    server.stop()
    ctx.processes.remove(server)
    restored_pg = ctx.stores.new_names()
    ctx.databases.append(("pg", restored_pg))
    pg_restore(ctx, restored_pg, dump)
    replay = Deployment(
        ctx.stores,
        restored_pg,
        ctx.ch_database(),
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
        auth="local",
    )
    code, out = ctx.run(replay, cur, "replay", "replay")
    restored = ctx.start(replay, cur, "restored", migrate=False)
    s1 = stable_snapshot(restored.port)
    projects_live = {p["name"]: p["id"] for p in s_live["projects"]["body"]}
    projects_after = {p["name"]: p["id"] for p in s1["projects"]["body"]}
    name = after["project"]
    runs_after = s1.get(f"runs:{name}", {}).get("body") or []
    # The documented recovery (data model 8.4: replay never creates a project):
    # create the project by name again, then replay into fresh tables once more.
    status, created = request(restored.port, "/api/v1/projects", method="POST", body={"name": name})
    restored.stop()
    ctx.processes.remove(restored)
    again = Deployment(
        ctx.stores,
        restored_pg,
        ctx.ch_database(),
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    code_again, out_again = ctx.run(again, cur, "replay-again", "replay")
    recovered = ctx.start(again, cur, "recovered", migrate=False)
    s2 = stable_snapshot(recovered.port)
    runs_recovered = s2.get(f"runs:{name}", {}).get("body") or []
    recovered.stop()
    ctx.processes.remove(recovered)
    keyed = Deployment(
        ctx.stores,
        restored_pg,
        replay.ch_database,
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
        auth="api-key",
    )
    authed = ctx.start(keyed, cur, "restored-auth", migrate=False)
    key_status = (
        request(authed.port, "/api/v1/projects", headers={"x-api-key": key})[0] if key else None
    )
    datasets = [d["name"] for d in (s1.get("/api/v1/datasets", {}).get("body") or [])]
    summary = _json(out)
    result.update(
        replay_exit=code,
        replay_summary=summary,
        before_backup_diff=diff(
            _only_projects(s_backup, set(projects_live) - {name}),
            _only_projects(s1, set(projects_live) - {name}),
        ),
        new_project={
            "name": name,
            "id_live": projects_live.get(name),
            "id_after_restore": projects_after.get(name),
            "runs_live": len(s_live.get(f"runs:{name}", {}).get("body") or []),
            "runs_after_restore": len(runs_after),
            "recreated_status": status,
            "id_recreated": (created or {}).get("id"),
            "runs_after_recreate_and_replay": len(runs_recovered),
            "replay_again_exit": code_again,
            "replay_again_summary": _json(out_again),
        },
        api_key_after_backup_status=key_status,
        dataset_after_backup_present=data["name"] in datasets if data else None,
    )
    live_runs = result["new_project"]["runs_live"]
    return _verdict(
        result,
        {
            "replay": code == 0 and code_again == 0,
            "earlier_reads_equal": result["before_backup_diff"]["equal"],
            "new_project_runs_dropped_as_documented": not runs_after
            and result["new_project"]["id_after_restore"] is None,
            "recreated_project_recovers_runs": len(runs_recovered) == live_runs > 0,
            "key_gone": key_status == 401,
            "dataset_gone": result["dataset_after_backup_present"] is False,
        },
    )


def _json(text: str) -> Any:
    try:
        return json.loads(text)
    except ValueError:
        return None


def _only_projects(snap: dict[str, Any], names: set[str]) -> dict[str, Any]:
    return {k: v for k, v in snap.items() if k.startswith("runs:") and k[5:] in names}


def _workspace(ctx: Context, dep: Deployment) -> str:
    return ctx.stores.psql(
        dep.pg_database, "SELECT id FROM workspaces ORDER BY created_at LIMIT 1"
    ).strip()


def blob_roots(ctx: Context) -> dict[str, Any]:
    """B-06: S3 objects restored into a file:// root, and the reverse."""
    cur = ctx.current
    dep = ctx.deployment(blob="s3")
    prefix = dep.blob_url.split("/", 3)[3]
    server = ctx.start(dep, cur, "s3")
    result: dict[str, Any] = {"corpus": _write(ctx, server, "b06")}
    s0 = stable_snapshot(server.port)
    reads0 = blob_reads(server.port, s0)
    server.stop()
    ctx.processes.remove(server)
    root = ctx.out / "file-root"
    result["copied_to_file"] = copy_out(ctx, prefix, root)
    on_file = Deployment(
        ctx.stores,
        dep.pg_database,
        dep.ch_database,
        f"file://{root}",
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    process = ctx.start(on_file, cur, "file", migrate=False)
    s1 = stable_snapshot(process.port)
    reads1 = blob_reads(process.port, s1)
    process.stop()
    ctx.processes.remove(process)
    back = f"drills/{uuid.uuid4().hex[:12]}"
    result["copied_to_s3"] = copy_in(ctx, root, back)
    on_s3 = Deployment(
        ctx.stores,
        dep.pg_database,
        dep.ch_database,
        f"s3://{ctx.stores.bucket}/{back}",
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    process = ctx.start(on_s3, cur, "s3-again", migrate=False)
    s2 = stable_snapshot(process.port)
    reads2 = blob_reads(process.port, s2)
    result.update(
        s3_to_file=diff(s0, s1),
        file_to_s3=diff(s0, s2),
        blob_reads=len(reads0),
        blob_reads_ok=sum(1 for r in reads0.values() if r["status"] == 200),
    )
    return _verdict(
        result,
        {
            "offloaded_or_attached_reads": bool(reads0)
            and all(r["status"] == 200 for r in reads0.values()),
            "s3_to_file_equal": result["s3_to_file"]["equal"] and reads1 == reads0,
            "file_to_s3_equal": result["file_to_s3"]["equal"] and reads2 == reads0,
        },
    )


class Stub:
    """An OpenAI-compatible stub on loopback (D10) that keeps only a hash of the
    Authorization header it receives, never the header."""

    def __init__(self, port: int) -> None:
        stub = self
        self.hashes: list[str] = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                header = self.headers.get("Authorization", "")
                stub.hashes.append(hashlib.sha256(header.encode()).hexdigest())
                length = int(self.headers.get("Content-Length", "0"))
                self.rfile.read(length)
                body = json.dumps(
                    {
                        "id": "chatcmpl-drill",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "gpt-golden",
                        "choices": [
                            {
                                "index": 0,
                                "finish_reason": "stop",
                                "message": {"role": "assistant", "content": "ok"},
                            }
                        ],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                    }
                ).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                self.do_POST()

            def log_message(self, *args: Any) -> None:
                return

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def _credential_test(
    process: Process, credential: str, *, through_worker: bool = False, timeout: float = 120
) -> dict[str, Any]:
    """`POST /provider-credentials/{id}/test`: synchronous through the proxy's egress
    path, or as a `credential_check` job a worker runs (`through_worker`)."""
    status, body = request(
        process.port,
        f"/api/v1/provider-credentials/{credential}/test",
        method="POST",
        body={"through_worker": through_worker},
    )
    if status == 200:
        return {"status": "ok" if body.get("ok") else "failed", "error": body.get("error")}
    if status != 202:
        return {
            "status": status,
            "error": (body or {}).get("detail") if isinstance(body, dict) else None,
        }
    job = body["id"]
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status, detail = request(process.port, f"/api/v1/jobs/{job}")
        if status == 200 and detail.get("status") in ("succeeded", "failed", "cancelled"):
            return {
                "status": detail["status"],
                "job": job,
                "result": detail.get("result"),
                "error": detail.get("last_error"),
            }
        time.sleep(1)
    return {"status": "timeout", "job": job}


def master_keys(ctx: Context) -> dict[str, Any]:
    """B-07: a restored metadata store under the same, a rotated and a wrong master key."""
    cur = ctx.current
    stub_port = ctx.lane.free_process_port()
    stub = Stub(stub_port)
    ctx.cleanups.append(stub.close)
    llm = {"ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1", "ORRERY_WORKER_LEASE_SECONDS": "10"}
    dep = ctx.deployment()
    dep.extra.update(llm, ORRERY_WORKER_COMMAND=cur.worker_command)
    server = ctx.start(dep, cur, "live")
    secret = "sk-drill-" + uuid.uuid4().hex
    expected = hashlib.sha256(f"Bearer {secret}".encode()).hexdigest()
    status, credential = request(
        server.port,
        "/api/v1/provider-credentials",
        method="POST",
        body={
            "name": "b07",
            "base_url": f"http://127.0.0.1:{stub_port}/v1",
            "api_key": secret,
            "default_model": "gpt-golden",
        },
    )
    result: dict[str, Any] = {"credential_status": status, "legs": {}}
    cid = credential["id"]
    before = len(stub.hashes)
    result["legs"]["live"] = _credential_test(server, cid)
    result["legs"]["live"]["stub_saw_the_secret"] = expected in stub.hashes[before:]
    result["legs"]["live_worker"] = _credential_test(server, cid, through_worker=True)
    server.stop()
    ctx.processes.remove(server)
    dump = ctx.out / "backup/pg.dump"
    pg_dump(ctx, dep.pg_database, dump)
    k1 = dep.master_key
    k2 = __import__("tools.drills.orrery", fromlist=["random_key"]).random_key()
    k3 = __import__("tools.drills.orrery", fromlist=["random_key"]).random_key()
    legs = {"same": (k1, []), "rotated": (k2, [k1]), "wrong": (k3, [])}
    for leg, (key, previous) in legs.items():
        database = ctx.stores.new_names()
        ctx.databases.append(("pg", database))
        pg_restore(ctx, database, dump)
        restored = Deployment(
            ctx.stores,
            database,
            dep.ch_database,
            dep.blob_url,
            master_key=key,
            previous_master_keys=previous,
            signing_key=dep.signing_key,
            extra=dict(dep.extra),
        )
        if leg == "rotated":
            code, _ = ctx.run(restored, cur, "rotate", "admin", "rotate-master-key")
            result["rotate_exit"] = code
        before = len(stub.hashes)
        process = ctx.start(restored, cur, f"restored-{leg}", migrate=False)
        outcome = _credential_test(process, cid)
        outcome["stub_calls"] = len(stub.hashes) - before
        outcome["stub_saw_the_secret"] = expected in stub.hashes[before:]
        outcome["alive_after"] = process.alive()
        process.stop()
        ctx.processes.remove(process)
        result["legs"][leg] = outcome
    leaks = _scan_logs(ctx, [k1, k2, k3, secret])
    result["key_material_in_logs"] = leaks
    legs_out = result["legs"]
    return _verdict(
        result,
        {
            "live_decrypts": legs_out["live"]["status"] == "ok",
            "same_key_decrypts": legs_out["same"]["status"] == "ok"
            and legs_out["same"]["stub_saw_the_secret"],
            "rotated_key_decrypts": legs_out["rotated"]["status"] == "ok"
            and legs_out["rotated"]["stub_saw_the_secret"]
            and result.get("rotate_exit") == 0,
            "wrong_key_refused_422": legs_out["wrong"]["status"] == 422
            and legs_out["wrong"]["stub_calls"] == 0
            and legs_out["wrong"]["alive_after"],
            "no_key_material_in_logs": not leaks,
        },
    )


def _scan_logs(ctx: Context, secrets: list[str]) -> list[str]:
    """Log files holding any secret in plain, base64, hex or a 12-character prefix."""
    import base64

    needles: list[bytes] = []
    for secret in secrets:
        raw = secret.encode()
        needles += [raw, raw[:12], base64.b64encode(raw), raw.hex().encode()]
        try:
            decoded = base64.b64decode(secret, validate=True)
            needles += [decoded.hex().encode(), base64.urlsafe_b64encode(decoded)]
        except ValueError:
            pass
    hits = []
    for path in (ctx.out / "logs").glob("*.log"):
        data = path.read_bytes()
        if any(n in data for n in needles):
            hits.append(path.name)
    return hits


def shredded(ctx: Context) -> dict[str, Any]:
    """B-08: shred a workspace's keys, restore a metadata backup from before the
    shred; the restored deployment shreds them again by itself (D17)."""
    cur = ctx.current
    stub_port = ctx.lane.free_process_port()
    stub = Stub(stub_port)
    ctx.cleanups.append(stub.close)
    dep = ctx.deployment()
    dep.extra.update(
        ORRERY_LLM_ALLOWED_HOSTS="127.0.0.1",
        ORRERY_WORKER_LEASE_SECONDS="10",
        ORRERY_WORKER_COMMAND=cur.worker_command,
    )
    server = ctx.start(dep, cur, "live")
    secret = "sk-drill-" + uuid.uuid4().hex
    _, credential = request(
        server.port,
        "/api/v1/provider-credentials",
        method="POST",
        body={
            "name": "b08",
            "base_url": f"http://127.0.0.1:{stub_port}/v1",
            "api_key": secret,
            "default_model": "gpt-golden",
        },
    )
    result: dict[str, Any] = {"before_shred": _credential_test(server, credential["id"])}
    dump = ctx.out / "backup/pg.dump"
    pg_dump(ctx, dep.pg_database, dump)
    workspace = _workspace(ctx, dep)
    code, _ = ctx.run(dep, cur, "shred", "admin", "shred-workspace-keys", "--workspace", workspace)
    result["shred_exit"] = code
    result["after_shred"] = _credential_test(server, credential["id"])
    server.stop()
    ctx.processes.remove(server)
    database = ctx.stores.new_names()
    ctx.databases.append(("pg", database))
    pg_restore(ctx, database, dump)
    keys_restored = ctx.stores.psql(database, "SELECT count(*) FROM workspace_keys").strip()
    restored = Deployment(
        ctx.stores,
        database,
        dep.ch_database,
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
        extra=dict(dep.extra),
    )
    process = ctx.start(restored, cur, "restored", migrate=False)
    deadline = time.monotonic() + 120
    outcome: dict[str, Any] = {}
    while time.monotonic() < deadline:
        before = len(stub.hashes)
        outcome = _credential_test(process, credential["id"])
        outcome["stub_calls"] = len(stub.hashes) - before
        if outcome["stub_calls"] == 0:
            break
        time.sleep(5)
    result.update(
        keys_in_restored_backup=keys_restored,
        restored_test=outcome,
        workspace_keys_after=ctx.stores.pg_json(
            database,
            (
                "SELECT coalesce(json_agg(row_to_json(k)::jsonb - 'wrapped_key' - "
                "'wrapped_dek'), '[]'::json) FROM workspace_keys k"
            ),
        ),
    )
    return _verdict(
        result,
        {
            "decrypts_before_shred": result["before_shred"].get("status") == "ok",
            "shred_refuses_422": code == 0 and result["after_shred"].get("status") == 422,
            "restore_shreds_again_422": outcome.get("stub_calls") == 0
            and outcome.get("status") == 422,
        },
    )


def incremental(ctx: Context) -> dict[str, Any]:
    """B-09: a chain of seven incremental ClickHouse backups; the last one restored."""
    cur = ctx.current
    dep = ctx.deployment()
    server = ctx.start(dep, cur, "live")
    sizes = []
    snap: dict[str, Any] = {}
    for index in range(7):
        corpus.loadgen(
            server.endpoint, f"b09-{index}", 300, ctx.out / f"ledger-{index}.jsonl", seed=index + 1
        )
        snap = stable_snapshot(server.port, run_details=50)
        base = (
            f" SETTINGS base_backup = {ch_s3(ctx, f'backups/b09-{dep.ch_database}-{index - 1}')}"
            if index
            else ""
        )
        started = time.monotonic()
        ctx.stores.ch(
            f"BACKUP DATABASE {dep.ch_database} TO "
            f"{ch_s3(ctx, f'backups/b09-{dep.ch_database}-{index}')}{base}"
        )
        keys = s3_keys(ctx, f"backups/b09-{dep.ch_database}-{index}/")
        size = sum(len(_s3(ctx, f"/{ctx.stores.bucket}/{k}")) for k in keys)
        sizes.append(
            {
                "backup": index,
                "objects": len(keys),
                "bytes": size,
                "seconds": round(time.monotonic() - started, 3),
            }
        )
    server.stop()
    ctx.processes.remove(server)
    target = ctx.stores.new_names()
    ctx.databases.append(("ch", target))
    started = time.monotonic()
    ctx.stores.ch(
        f"RESTORE DATABASE {dep.ch_database} AS {target} FROM "
        f"{ch_s3(ctx, f'backups/b09-{dep.ch_database}-6')}"
    )
    restore_seconds = time.monotonic() - started
    restored = Deployment(
        ctx.stores,
        dep.pg_database,
        target,
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    process = ctx.start(restored, cur, "restored", migrate=False)
    s1 = stable_snapshot(process.port, run_details=50)
    result: dict[str, Any] = {
        "sizes": sizes,
        "restore_seconds": round(restore_seconds, 3),
        "api_diff": diff(snap, s1),
    }
    return _verdict(
        result, {"read_backs_equal": result["api_diff"]["equal"], "seven_backups": len(sizes) == 7}
    )


PGDATA = "/var/lib/postgresql/18/docker"
PITR_OVERRIDE = """services:
  postgres:
    command: ["postgres", "-c", "wal_level=replica", "-c", "archive_mode=on",
              "-c", "archive_command=cp %p /var/lib/postgresql/wal/%f", "-c", "archive_timeout=5"]
"""


def point_in_time(ctx: Context) -> dict[str, Any]:
    """B-05: Postgres recovered from a base backup and its WAL archive to a moment
    between two writes, with ClickHouse and the blob store from later."""
    cur = ctx.current
    override = ctx.out / "pitr.yml"
    override.write_text(PITR_OVERRIDE)
    ctx.stores.down(volumes=True)
    ctx.stores.compose_files[:] = [str(override)]

    def reset() -> None:
        ctx.stores.down(volumes=True)
        ctx.stores.compose_files.clear()
        ctx.stores.up()

    ctx.cleanups.append(reset)
    ctx.stores.up()
    ctx.stores.compose(
        "exec", "-T", "-u", "postgres", "postgres", "mkdir", "-p", "/var/lib/postgresql/wal"
    )
    dep = ctx.deployment()
    server = ctx.start(dep, cur, "live")
    result: dict[str, Any] = {"before_base": corpus.sdk_traces(server.endpoint, "pitr-a")}
    ctx.stores.compose(
        "exec",
        "-T",
        "-u",
        "postgres",
        "postgres",
        "pg_basebackup",
        "-U",
        ctx.stores.user,
        "-D",
        "/var/lib/postgresql/base",
        "-Ft",
        "-z",
        "-X",
        "stream",
    )
    result["after_base"] = corpus.sdk_traces(server.endpoint, "pitr-b")
    s_target = stable_snapshot(server.port)
    time.sleep(2)
    target = ctx.stores.psql("postgres", "SELECT now()").strip()
    time.sleep(2)
    result["after_target"] = corpus.sdk_traces(server.endpoint, "pitr-c")
    ctx.stores.psql("postgres", "SELECT pg_switch_wal()")
    time.sleep(8)
    server.stop()
    ctx.processes.remove(server)
    ctx.stores.psql("postgres", "SELECT pg_switch_wal()")
    time.sleep(8)
    ctx.stores.compose("stop", "postgres")
    started = time.monotonic()
    script = (
        f"set -e; rm -rf {PGDATA}; mkdir -p {PGDATA}; "
        f"tar -xzf /var/lib/postgresql/base/base.tar.gz -C {PGDATA}; "
        f"tar -xzf /var/lib/postgresql/base/pg_wal.tar.gz -C {PGDATA}/pg_wal; "
        f"touch {PGDATA}/recovery.signal; "
        f"printf \"restore_command = 'cp /var/lib/postgresql/wal/%%f %%p'\\n"
        f"recovery_target_time = '{target}'\\nrecovery_target_action = 'promote'\\n\" "
        f">> {PGDATA}/postgresql.auto.conf; chown -R postgres:postgres {PGDATA}; "
        f"chmod 700 {PGDATA}"
    )
    ctx.stores.compose("run", "--rm", "--no-deps", "--entrypoint", "sh", "postgres", "-c", script)
    ctx.stores.compose("up", "-d", "--wait", "postgres")
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        try:
            if ctx.stores.psql("postgres", "SELECT pg_is_in_recovery()").strip() == "f":
                break
        except Exception:
            pass
        time.sleep(1)
    result["recovery_seconds"] = round(time.monotonic() - started, 3)
    result["target_time"] = target
    names = set(ctx.stores.psql(dep.pg_database, "SELECT name FROM projects").split())
    result["projects_after_recovery"] = sorted(names)
    restored = ctx.start(dep, cur, "recovered", migrate=False)
    s1 = stable_snapshot(restored.port)
    restored.stop()
    ctx.processes.remove(restored)
    replay = Deployment(
        ctx.stores,
        dep.pg_database,
        ctx.ch_database(),
        dep.blob_url,
        master_key=dep.master_key,
        signing_key=dep.signing_key,
    )
    code, out = ctx.run(replay, cur, "replay", "replay")
    replayed = ctx.start(replay, cur, "replayed", migrate=False)
    s2 = stable_snapshot(replayed.port)
    kept = {k for k in s_target if k.startswith("runs:golden-pitr-")}
    result.update(
        replay_exit=code,
        replay_summary=_json(out),
        recovered_diff=diff(
            {k: s_target[k] for k in kept}, {k: s1.get(k, {"status": 0}) for k in kept}
        ),
        replayed_diff=diff(
            {k: s_target[k] for k in kept}, {k: s2.get(k, {"status": 0}) for k in kept}
        ),
        after_target_runs_replayed=len(s2.get("runs:golden-pitr-c-sdk", {}).get("body") or []),
    )
    return _verdict(
        result,
        {
            "recovered_to_target": "golden-pitr-b-sdk" in names
            and "golden-pitr-c-sdk" not in names,
            "earlier_reads_equal": result["recovered_diff"]["equal"],
            "replay": code == 0,
            "replay_keeps_earlier_reads": result["replayed_diff"]["equal"],
            "later_project_dropped_as_documented": result["after_target_runs_replayed"] == 0,
        },
    )


#: U-08's store images: the pinned or an older minor before, the newest stable after.
STORES_BEFORE = {"postgres": "postgres:18.4-alpine"}
STORES_AFTER = {
    "clickhouse": "clickhouse/clickhouse-server:26.9.27.3",
    "postgres": "postgres:18.6-alpine",
    "s3": "chrislusf/seaweedfs:4.53",
}


def _override(ctx: Context, name: str, images: dict[str, str]) -> str:
    for image in images.values():
        subprocess.run(
            ["docker", "pull", "-q", image],
            env=base_env(),
            check=True,
            capture_output=True,
            timeout=1800,
        )
    path = ctx.out / f"{name}.yml"
    path.write_text(
        "services:\n"
        + "".join(f"  {service}:\n    image: {image}\n" for service, image in images.items())
    )
    return str(path)


def stores_upgrade(ctx: Context) -> dict[str, Any]:
    """U-08: ClickHouse 26.8 to the newest stable, Postgres 18.4 to 18.6 and SeaweedFS
    4.48 to 4.53, data in place; then the integration suite on the upgraded stores."""
    cur = ctx.current
    before_file = _override(ctx, "stores-before", STORES_BEFORE)
    after_file = _override(ctx, "stores-after", STORES_AFTER)
    ctx.stores.down(volumes=True)
    ctx.stores.compose_files[:] = [before_file]

    def reset() -> None:
        ctx.stores.down(volumes=True)
        ctx.stores.compose_files.clear()
        ctx.stores.up()

    ctx.cleanups.append(reset)
    ctx.stores.up()
    dep = ctx.deployment(blob="s3")
    server = ctx.start(dep, cur, "before")
    result: dict[str, Any] = {"corpus": _write(ctx, server, "u08")}
    s0 = stable_snapshot(server.port)
    reads0 = blob_reads(server.port, s0)
    server.stop()
    ctx.processes.remove(server)
    rows0 = _rows(ctx, dep)
    versions_before = _store_versions(ctx)
    ctx.stores.compose_files[:] = [after_file]
    started = time.monotonic()
    ctx.stores.compose("up", "-d", "--wait")
    result["store_restart_seconds"] = round(time.monotonic() - started, 3)
    versions_after = _store_versions(ctx)
    after = ctx.start(dep, cur, "after", migrate=True)
    s1 = stable_snapshot(after.port)
    reads1 = blob_reads(after.port, s1)
    after.stop()
    ctx.processes.remove(after)
    rows1 = _rows(ctx, dep, rows0)
    result.update(
        images={"before": STORES_BEFORE, "after": STORES_AFTER},
        versions_before=versions_before,
        versions_after=versions_after,
        api_diff=diff(s0, s1),
        rows=_compare(ctx, rows0, rows1),
    )
    checks = {
        "versions_changed": all(versions_before[k] != versions_after[k] for k in versions_after),
        "read_backs_equal": result["api_diff"]["equal"],
        "blob_reads_equal": reads0 == reads1 and bool(reads0),
        "rows_equal": result["rows"]["pg"]["equal"] and result["rows"]["ch"]["equal"],
    }
    if ctx.options.get("integration"):
        result["integration"] = _integration(ctx)
        checks["integration_suite"] = result["integration"]["exit"] == 0
    return _verdict(result, checks)


def _integration(ctx: Context) -> dict[str, Any]:
    """`cargo test -- --ignored` (what scripts/test-integration.sh runs) on these stores."""
    s = ctx.lane.settings
    env = {
        **base_env(),
        "CARGO_INCREMENTAL": "0",
        "CARGO_PROFILE_DEV_DEBUG": "0",
        "ORRERY_CLICKHOUSE_URL": ctx.stores.ch_url,
        "ORRERY_CLICKHOUSE_USER": ctx.stores.ch_user,
        "ORRERY_CLICKHOUSE_PASSWORD": ctx.stores.ch_password,
        "ORRERY_DATABASE_URL": ctx.stores.pg_url("orrery"),
        "ORRERY_TEST_S3_URL": f"s3://{ctx.stores.bucket}",
        "AWS_ENDPOINT_URL": ctx.stores.s3_endpoint,
        "AWS_ACCESS_KEY_ID": s.get("ORRERY_S3_ACCESS_KEY_ID", "orrery"),
        "AWS_SECRET_ACCESS_KEY": s.get("ORRERY_S3_SECRET_ACCESS_KEY", "orrery-dev-secret"),
        "AWS_REGION": "us-east-1",
        "AWS_ALLOW_HTTP": "true",
    }
    log = ctx.log("integration")
    started = time.monotonic()
    with log.open("ab") as out:
        code = subprocess.run(
            ["cargo", "test", "--workspace", "--locked", "--", "--ignored"],
            cwd=ROOT,
            env=env,
            stdout=out,
            stderr=subprocess.STDOUT,
            timeout=7200,
            check=False,
        ).returncode
    text = log.read_text(errors="replace")
    passed = sum(int(m) for m in __import__("re").findall(r"test result: \w+\. (\d+) passed", text))
    failed = sum(int(m) for m in __import__("re").findall(r"; (\d+) failed", text))
    return {
        "exit": code,
        "passed": passed,
        "failed": failed,
        "seconds": round(time.monotonic() - started, 1),
    }


def _store_versions(ctx: Context) -> dict[str, str]:
    return {
        "clickhouse": ctx.stores.ch("SELECT version()").strip(),
        "postgres": ctx.stores.psql("postgres", "SHOW server_version").strip(),
        "s3": ctx.stores.compose("images", "--format", "json", "s3").stdout.decode()[:300],
    }


DRILLS = {
    "B-01": quiesced,
    "B-02": live,
    "B-03": rebuild,
    "B-04": older_postgres,
    "B-05": point_in_time,
    "B-06": blob_roots,
    "B-07": master_keys,
    "B-08": shredded,
    "B-09": incremental,
    "U-08": stores_upgrade,
}

__all__ = ["DRILLS", "Binary", "shutil"]
