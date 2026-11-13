"""Upgrade drills U-01 to U-11 of the robustness plan (RB 5.1), with real binaries.

N is this tree's build; N-1 is a build of an earlier main commit (`--previous`).
Each drill returns its measurements and a `verdict`: `passed`, `finding` (an oracle
failed: the details say which) or `not_applicable` (the revision pair cannot
exercise it, with the reason). Read-backs are API snapshots (`snapshot.py`) and raw
store rows (`stores.compare_rows`).
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import random
import re
import secrets
import signal
import subprocess
import time
import uuid
from collections.abc import Callable
from pathlib import Path
from typing import Any

from . import corpus
from .context import Context, bootstrap_key
from .lane import ROOT
from .orrery import Binary, Deployment, Process, git, request
from .snapshot import diff, snapshot, stable_snapshot

#: Postgres tables a starting server writes rows of its own into (model prices
#: seeded by a migration, the scheduler's and compactor's bookkeeping, archive
#: scrub cursors). Earlier rows must survive; added ones are not a difference.
SERVER_TABLES = frozenset(
    {
        "model_prices",
        "job_audit",
        "job_groups",
        "jobs",
        "job_receipts",
        "rate_limit_buckets",
        "archive_scrub_cursors",
        "archive_scrub_retries",
        "archive_scrub_tombstones",
        "_sqlx_migrations",
    }
)
#: Postgres columns a server rewrites while it runs, never from client data.
VOLATILE_COLUMNS = frozenset({"last_used_at", "heartbeat_at", "updated_at"})


#: Migration bookkeeping changes by design across an upgrade (new versions, and
#: the renumbered rule-tie migration moved from 25 to 37); `_compare` reports it
#: apart from the data.
BOOKKEEPING = frozenset({"_sqlx_migrations", "orrery_schema_migrations"})


def _rows(
    ctx: Context, deployment: Deployment, like: dict[str, Any] | None = None
) -> dict[str, Any]:
    """Store rows; ClickHouse rows hashed over the columns `like` hashed, if given."""
    columns = {t: v["hashed"] for t, v in like["ch"].items()} if like else None
    return {
        "pg": ctx.stores.pg_rows(deployment.pg_database),
        "ch": ctx.stores.ch_rows(deployment.ch_database, columns),
    }


def _compare(
    ctx: Context, before: dict[str, Any], after: dict[str, Any], *, grown: bool = False
) -> dict[str, Any]:
    """Rows on common columns; `grown` when the drill wrote more since `before`, so
    every table only has to keep its earlier rows. Migration bookkeeping is listed
    under `migrations`, not compared."""
    from .stores import compare_rows

    def drop(rows: dict[str, Any]) -> dict[str, Any]:
        return {
            table: {
                "columns": [c for c in data["columns"] if c not in VOLATILE_COLUMNS],
                "rows": data["rows"],
            }
            for table, data in rows.items()
            if table not in BOOKKEEPING
        }

    def data(rows: dict[str, Any]) -> dict[str, Any]:
        return {t: v for t, v in rows.items() if t not in BOOKKEEPING}

    migrations = {
        "pg_rows": [
            len(before["pg"].get("_sqlx_migrations", {}).get("rows", [])),
            len(after["pg"].get("_sqlx_migrations", {}).get("rows", [])),
        ],
        "pg_versions_after": sorted(
            int(r["version"]) for r in after["pg"].get("_sqlx_migrations", {}).get("rows", [])
        ),
        "ch_rows": [
            len(before["ch"].get("orrery_schema_migrations", {}).get("hashes", [])),
            len(after["ch"].get("orrery_schema_migrations", {}).get("hashes", [])),
        ],
    }
    return {
        "pg": compare_rows(
            drop(before["pg"]),
            drop(after["pg"]),
            superset_tables=frozenset(after["pg"]) if grown else SERVER_TABLES,
        ),
        "ch": compare_rows(
            data(before["ch"]),
            data(after["ch"]),
            superset_tables=frozenset(after["ch"]) if grown else frozenset(),
        ),
        "migrations": migrations,
    }


def _write(ctx: Context, process: Process, tag: str) -> dict[str, Any]:
    manifest = corpus.write(process, tag, ctx.out, load_requests=ctx.options["load"])
    failed = [name for name, step in manifest["steps"].items() if not step["ok"]]
    manifest["failed_steps"] = failed
    return manifest


def _verdict(result: dict[str, Any], checks: dict[str, bool]) -> dict[str, Any]:
    result["checks"] = checks
    result["verdict"] = "passed" if all(checks.values()) else "finding"
    return result


def _replay(ctx: Context, deployment: Deployment, binary: Binary, name: str) -> dict[str, Any]:
    """Rebuilds a fresh ClickHouse database from the deployment's archive."""
    fresh = ctx.ch_database()
    rebuilt = Deployment(
        ctx.stores,
        deployment.pg_database,
        fresh,
        deployment.blob_url,
        master_key=deployment.master_key,
        previous_master_keys=deployment.previous_master_keys,
        signing_key=deployment.signing_key,
        auth=deployment.auth,
    )
    started = time.monotonic()
    code, out = ctx.run(rebuilt, binary, name, "replay")
    seconds = time.monotonic() - started
    summary: Any = None
    try:
        summary = json.loads(out)
    except ValueError:
        summary = None
    return {
        "database": fresh,
        "deployment": rebuilt,
        "exit": code,
        "seconds": round(seconds, 3),
        "summary": summary,
    }


def upgrade(ctx: Context, drill: str) -> dict[str, Any]:
    """U-01, U-02, U-03, U-04: N-1 writes, N takes over (or replays), reads compared."""
    prev, cur = ctx.prev, ctx.current
    result: dict[str, Any] = {"previous": prev.label}
    dep = ctx.deployment()
    old = ctx.start(dep, prev, "prev")
    result["corpus"] = _write(ctx, old, "old")
    s0 = stable_snapshot(old.port)
    ctx.save("snapshot-prev", s0)
    old.stop()
    ctx.processes.remove(old)
    checks: dict[str, bool] = {"corpus_written": not result["corpus"]["failed_steps"]}
    if drill == "U-04":
        # Archive compatibility: N migrates the metadata store, then rebuilds the
        # trace store from the archive N-1 wrote; reads must equal N-1's live reads.
        code, _ = ctx.run(dep, cur, "migrate", "migrate")
        replay = _replay(ctx, dep, cur, "replay")
        rebuilt = ctx.start(replay.pop("deployment"), cur, "replayed", migrate=False)
        s1 = stable_snapshot(rebuilt.port)
        ctx.save("snapshot-replayed", s1)
        result["replay"] = replay
        result["api_diff"] = diff(s0, s1)
        checks.update(
            migrate=code == 0,
            replay=replay["exit"] == 0,
            read_backs_equal=result["api_diff"]["equal"],
        )
        return _verdict(result, checks)
    rows0 = _rows(ctx, dep)
    if drill == "U-03":
        for table in ctx.stores.ch_tables(dep.ch_database):
            ctx.stores.ch(f"SYSTEM STOP MERGES {dep.ch_database}.{table}")
    parts0 = ctx.stores.parts(dep.ch_database)
    started = time.monotonic()
    new = ctx.start(dep, cur, "new")
    result["upgrade_ready_seconds"] = round(time.monotonic() - started, 3)
    s1 = stable_snapshot(new.port)
    ctx.save("snapshot-upgraded", s1)
    result["api_diff"] = diff(s0, s1)
    checks["read_backs_equal"] = result["api_diff"]["equal"]
    if drill == "U-03":
        parts1 = ctx.stores.parts(dep.ch_database)
        kept = {t: [p for p in names if p not in parts1.get(t, [])] for t, names in parts0.items()}
        result["parts"] = {
            "before": {t: len(v) for t, v in parts0.items()},
            "after": {t: len(v) for t, v in parts1.items()},
            "merged_away": {t: v for t, v in kept.items() if v},
        }
        checks["old_parts_unmerged"] = not result["parts"]["merged_away"]
    if drill == "U-02":
        result["corpus_new"] = _write(ctx, new, "new")
        checks["new_corpus_written"] = not result["corpus_new"]["failed_steps"]
        s1 = stable_snapshot(new.port)
        ctx.save("snapshot-both", s1)
    new.stop()
    ctx.processes.remove(new)
    rows1 = _rows(ctx, dep, rows0)
    result["rows"] = _compare(ctx, rows0, rows1, grown=drill == "U-02")
    checks["rows_kept"] = result["rows"]["pg"]["equal"] and result["rows"]["ch"]["equal"]
    if drill in ("U-02", "U-03"):
        # Both archive generations (U-02) or the unmerged old parts (U-03) against a
        # fresh rebuild by N: digest(replay) == digest(live).
        replay = _replay(ctx, dep, cur, "replay")
        rebuilt = ctx.start(replay.pop("deployment"), cur, "replayed", migrate=False)
        s2 = stable_snapshot(rebuilt.port)
        ctx.save("snapshot-replayed", s2)
        result["replay"] = replay
        result["replay_diff"] = diff(s1, s2)
        checks.update(replay=replay["exit"] == 0, replay_equals_live=result["replay_diff"]["equal"])
    if drill == "U-03":
        for table in ctx.stores.ch_tables(dep.ch_database):
            ctx.stores.ch(f"SYSTEM START MERGES {dep.ch_database}.{table}")
    return _verdict(result, checks)


def rolling(ctx: Context) -> dict[str, Any]:
    """U-05: schema N, then N-1 ingest with N api and worker (and the reverse leg)."""
    prev, cur = ctx.prev, ctx.current
    seconds = ctx.options["rolling_seconds"]
    rate = ctx.options["rolling_rate"]
    result: dict[str, Any] = {"previous": prev.label, "window_seconds": seconds, "rate": rate}
    dep = ctx.deployment()
    seed = ctx.start(dep, prev, "prev-seed")
    result["corpus"] = _write(ctx, seed, "old")
    seed.stop()
    ctx.processes.remove(seed)
    code, _ = ctx.run(dep, cur, "migrate", "migrate")
    # Split api roles of early binaries (82c97241) require a shared worker token,
    # a setting later binaries no longer have.
    dep.extra["ORRERY_WORKER_TOKEN"] = secrets.token_urlsafe(48)
    checks: dict[str, bool] = {
        "migrate": code == 0,
        "corpus_written": not result["corpus"]["failed_steps"],
    }
    legs: dict[str, dict[str, Any]] = {}
    for leg, (ingest_bin, api_bin) in {
        "old-ingest": (prev, cur),
        "new-ingest": (cur, prev),
    }.items():
        ingest = ctx.start(dep, ingest_bin, f"{leg}-ingest", role="ingest", migrate=False)
        api = ctx.start(dep, api_bin, f"{leg}-api", role="api", migrate=False)
        other_api = ctx.start(dep, ingest_bin, f"{leg}-api-other", role="api", migrate=False)
        worker = ctx.start(dep, cur, f"{leg}-worker", role="worker", migrate=False)
        ledger = ctx.out / f"ledger-{leg}.jsonl"
        load = subprocess.Popen(
            [
                str(ROOT / "target/debug/orrery-loadgen"),
                "--endpoint",
                ingest.endpoint,
                "--kind",
                "single",
                "--seed",
                str(ctx.options["seed"] + len(legs) * 1000),
                "--requests",
                str(seconds * rate),
                "--rate",
                str(rate),
                "--concurrency",
                "8",
                "--project",
                f"rolling-{leg}",
                "--ledger",
                str(ledger),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        chunks: list[dict[str, Any]] = []
        started = time.monotonic()
        index = 0
        while load.poll() is None:
            chunks.append(corpus.write(ingest, f"{leg}-{index}", ctx.out, ingest_only=True))
            index += 1
            time.sleep(min(60, max(1, seconds / 10)))
            if time.monotonic() - started > seconds + 600:
                load.kill()
                break
        summary = json.loads(load.communicate()[0] or "{}")
        acknowledged = []
        for line in ledger.read_text().splitlines():
            row = json.loads(line)
            if row.get("status") in (200, 201, 202):
                acknowledged += [op["run"] for op in row.get("ops", [])]
        unreadable = {}
        for name, process in (("api", api), ("api-other", other_api)):
            missing = [
                run
                for run in acknowledged
                if request(process.port, f"/api/v1/runs/{run}?trace_id={run}")[0] != 200
            ]
            unreadable[name] = missing[:20]
        prev_api, cur_api = (other_api, api) if ingest_bin is prev else (api, other_api)
        reads_prev, reads_cur = snapshot(prev_api.port), snapshot(cur_api.port)
        cursors = _cross_cursors(prev_api, cur_api, f"rolling-{leg}")
        legs[leg] = {
            "cross_cursors": cursors,
            "load": summary,
            "acknowledged": len(acknowledged),
            "unreadable": {k: len(v) for k, v in unreadable.items()},
            "unreadable_sample": unreadable,
            "corpus_chunks": len(chunks),
            "corpus_failed_steps": sorted(
                {s for c in chunks for s, v in c["steps"].items() if not v["ok"]}
            ),
            "readers_diff": diff(reads_prev, reads_cur),
        }
        for process in (ingest, api, other_api, worker):
            process.stop()
            ctx.processes.remove(process)
        checks[f"{leg}:all_writes_acknowledged"] = summary.get("http_successes") == summary.get(
            "requests"
        ) and not summary.get("transport_errors")
        checks[f"{leg}:acknowledged_readable"] = not any(unreadable.values())
        checks[f"{leg}:corpus_chunks"] = not legs[leg]["corpus_failed_steps"]
        checks[f"{leg}:readers_agree"] = legs[leg]["readers_diff"]["equal"]
        # ADR 0038: a newer API continues an older walk; an older one refuses a newer
        # cursor with 400 (cursor_version_unsupported once it knows the code), and N
        # refuses a cursor of a later version than its own with that code.
        older = cursors["N to N-1"]
        newer = cursors["N+1 to N"]
        checks[f"{leg}:cursors_newer_reads_older"] = cursors["N-1 to N"]["same_page"]
        checks[f"{leg}:cursors_older_refuses_newer"] = older["same_page"] or (
            older["status"][1] == 400
        )
        checks[f"{leg}:cursors_later_version_refused"] = newer["status"] == 400 and (
            newer["code"] == "cursor_version_unsupported"
        )
    result["legs"] = legs
    result["full_30_minute_window"] = seconds >= 1800
    return _verdict(result, checks)


def _cross_cursors(prev_api: Process, cur_api: Process, project: str) -> dict[str, Any]:
    """A page cursor one version hands out, continued by the other version, reads
    the same next page as when the same version continues it (mixed fleets)."""
    from .snapshot import WIDE_RANGE

    status, projects = request(cur_api.port, f"/api/v1/projects?name_contains={project}")
    pid = projects["items"][0]["id"] if status == 200 and projects.get("items") else None
    body = {"project_ids": [pid], "time_range": WIDE_RANGE, "limit": 7}
    out: dict[str, Any] = {}
    for name, (first, second) in {
        "N-1 to N": (prev_api, cur_api),
        "N to N-1": (cur_api, prev_api),
    }.items():
        _, page = request(first.port, "/api/v1/runs/query", method="POST", body=body)
        cursor = (page or {}).get("next_cursor")
        same = request(
            first.port, "/api/v1/runs/query", method="POST", body={**body, "cursor": cursor}
        )
        other = request(
            second.port, "/api/v1/runs/query", method="POST", body={**body, "cursor": cursor}
        )
        ids = [[r["id"] for r in (p or {}).get("items", [])] for _, p in (same, other)]
        out[name] = {
            "status": [same[0], other[0]],
            "code": _error_code(other[1]),
            "same_page": bool(cursor)
            and same[0] == other[0] == 200
            and ids[0] == ids[1]
            and bool(ids[0]),
        }
    # N's cursor as a later version would write it (`runs2.` becomes `runs3.`).
    _, page = request(cur_api.port, "/api/v1/runs/query", method="POST", body=body)
    cursor = (page or {}).get("next_cursor") or ""
    kind, _, position = cursor.partition(".")
    family = kind.rstrip("0123456789")
    later = f"{family}{int(kind[len(family) :] or 0) + 1}.{position}" if family else cursor
    status, answer = request(
        cur_api.port, "/api/v1/runs/query", method="POST", body={**body, "cursor": later}
    )
    out["N+1 to N"] = {"cursor_kind": later.partition(".")[0], "status": status}
    out["N+1 to N"]["code"] = _error_code(answer)
    return out


def _error_code(body: Any) -> str | None:
    """The `code` of an orrery API error body, if it is one."""
    error = body.get("error") if isinstance(body, dict) else None
    return error.get("code") if isinstance(error, dict) else None


#: `orrery_meta::RENUMBERED_MIGRATIONS`: (recorded version, current version).
RENUMBERED = ((25, 37),)

REFUSAL = re.compile(rb"(does not know|missing in the resolved migrations|newer schema)")


def downgrade(ctx: Context) -> dict[str, Any]:
    """U-06: N-1's migrate and N-1's default start refuse schema N; data untouched."""
    prev, cur = ctx.prev, ctx.current
    dep = ctx.deployment()
    seed = ctx.start(dep, cur, "seed")
    result: dict[str, Any] = {"previous": prev.label, "corpus": _write(ctx, seed, "new")}
    s0 = stable_snapshot(seed.port)
    seed.stop()
    ctx.processes.remove(seed)
    rows0 = _rows(ctx, dep)
    code, _ = ctx.run(dep, prev, "prev-migrate", "migrate")
    text = ctx.log("prev-migrate").read_bytes()
    result["migrate_exit"] = code
    result["migrate_refusal"] = [m.decode() for m in sorted(set(REFUSAL.findall(text)))]
    process = ctx.start(dep, prev, "prev-serve", ready=False)
    with contextlib.suppress(subprocess.TimeoutExpired):
        process.popen.wait(60)
    result["serve_exit"] = process.popen.poll()
    process.stop()
    ctx.processes.remove(process)
    rows1 = _rows(ctx, dep, rows0)
    result["rows"] = _compare(ctx, rows0, rows1)
    after = ctx.start(dep, cur, "after", migrate=False)
    s1 = stable_snapshot(after.port)
    result["api_diff"] = diff(s0, s1)
    return _verdict(
        result,
        {
            "migrate_refused": code != 0 and bool(result["migrate_refusal"]),
            "serve_refused": result["serve_exit"] not in (None, 0),
            "rows_untouched": result["rows"]["pg"]["equal"] and result["rows"]["ch"]["equal"],
            "read_backs_equal": result["api_diff"]["equal"],
        },
    )


def crash_migration(ctx: Context) -> dict[str, Any]:
    """U-07: kill N's migrate inside each pending Postgres migration, and at random
    instants of the ClickHouse migrations; the rerun completes, data is untouched."""
    prev, cur = ctx.prev, ctx.current
    result: dict[str, Any] = {"previous": prev.label, "postgres": [], "clickhouse": []}
    base = ctx.deployment()
    seed = ctx.start(base, prev, "seed")
    result["corpus"] = _write(ctx, seed, "old")
    seed.stop()
    ctx.processes.remove(seed)
    rows0 = _rows(ctx, base)
    reference = ctx.deployment(tag="reference")
    code, _ = ctx.run(reference, cur, "reference-migrate", "migrate")
    ref_schema = _pg_schema(ctx, reference.pg_database)
    ref_ch = _ch_schema(ctx, reference.ch_database)
    files = sorted((ctx.current.source / "crates/orrery-meta/migrations").glob("*.sql"))
    recorded = dict(
        line.split("|")
        for line in ctx.stores.psql(
            base.pg_database, "SELECT version, encode(checksum, 'hex') FROM _sqlx_migrations"
        ).split()
    )
    applied = {int(v) for v in recorded}
    # A base that records a renumbered migration under its earlier version (main
    # from 2c71629e to 1dc63e75): N adopts it first, so it counts as applied at its
    # current version, and every trial after the first starts from the adoption.
    renumbered: list[tuple[int, int]] = []
    for old, new in RENUMBERED:
        moved = next(f for f in files if int(f.name.split("_")[0]) == new)
        if recorded.get(str(old)) == hashlib.sha384(moved.read_bytes()).hexdigest():
            renumbered.append((old, new))
            applied = (applied - {old}) | {new}
    result["renumbered"] = renumbered
    pending = [p for p in files if int(p.name.split("_")[0]) not in applied]
    checks: dict[str, bool] = {"reference_migrate": code == 0}
    for index, migration in enumerate(pending):
        trial = _trial_copy(ctx, base)
        # Bring the copy to just before this migration the way sqlx would, then
        # let N's migrate run this one's statements and block on recording it.
        if index:
            for old, new in renumbered:
                ctx.stores.psql(
                    trial.pg_database,
                    f"UPDATE _sqlx_migrations SET version = {new} WHERE version = {old}",
                )
        for earlier in pending[:index]:
            _apply_like_sqlx(ctx, trial.pg_database, earlier)
        release = _lock(ctx, trial.pg_database, "_sqlx_migrations", mode="SHARE")
        process = subprocess.Popen(
            [str(cur.path), "migrate"],
            env=trial.env(),
            stdout=subprocess.DEVNULL,
            stderr=ctx.log(f"crash-{migration.stem}").open("ab"),
            start_new_session=True,
        )
        reached = _wait_blocked(ctx, trial.pg_database, timeout=60)
        process.send_signal(signal.SIGKILL)
        process.wait(30)
        release()
        # Recorded with this migration's own checksum: a renumbered row under the
        # same version is the earlier migration, not this one.
        after_kill = dict(
            line.split("|")
            for line in ctx.stores.psql(
                trial.pg_database,
                "SELECT version, encode(checksum, 'hex') FROM _sqlx_migrations",
            ).split()
        )
        version = int(migration.name.split("_")[0])
        own = hashlib.sha384(migration.read_bytes()).hexdigest()
        code, _ = ctx.run(trial, cur, f"rerun-{migration.stem}", "migrate")
        rows = _rows(ctx, trial, rows0)
        entry = {
            "migration": migration.name,
            "blocked_on_record": reached,
            "recorded_after_kill": after_kill.get(str(version)) == own,
            "held_at": "renumbering adoption" if renumbered and not index else "recording",
            "rerun_exit": code,
            "schema_equal": _pg_schema(ctx, trial.pg_database) == ref_schema,
            "rows_kept": _compare(ctx, rows0, rows)["pg"]["equal"],
        }
        result["postgres"].append(entry)
        checks[f"pg:{migration.name}"] = (
            reached
            and not entry["recorded_after_kill"]
            and code == 0
            and entry["schema_equal"]
            and entry["rows_kept"]
        )
    # ClickHouse has no transactions: random kill instants over a timed run.
    timed = _trial_copy(ctx, base)
    started = time.monotonic()
    ctx.run(timed, cur, "timed-migrate", "migrate")
    duration = max(time.monotonic() - started, 0.05)
    rng = random.Random(ctx.options["seed"])
    for index in range(ctx.options["trials"]):
        delay = rng.uniform(0, duration)
        trial = _trial_copy(ctx, base)
        process = subprocess.Popen(
            [str(cur.path), "migrate"],
            env=trial.env(),
            stdout=subprocess.DEVNULL,
            stderr=ctx.log("crash-random").open("ab"),
            start_new_session=True,
        )
        time.sleep(delay)
        process.send_signal(signal.SIGKILL)
        process.wait(30)
        code, _ = ctx.run(trial, cur, "rerun-random", "migrate")
        entry = {
            "delay_seconds": round(delay, 4),
            "rerun_exit": code,
            "ch_schema_equal": _ch_schema(ctx, trial.ch_database) == ref_ch,
            "pg_schema_equal": _pg_schema(ctx, trial.pg_database) == ref_schema,
            "rows_kept": _compare(ctx, rows0, _rows(ctx, trial, rows0))["ch"]["equal"],
        }
        result["clickhouse"].append(entry)
        checks[f"random:{index}"] = (
            code == 0
            and entry["ch_schema_equal"]
            and entry["pg_schema_equal"]
            and entry["rows_kept"]
        )
    result["timed_migrate_seconds"] = round(duration, 3)
    return _verdict(result, checks)


def _apply_like_sqlx(ctx: Context, database: str, migration: Path) -> None:
    """Applies one migration file and records it as sqlx does (SHA-384 checksum)."""
    sql = migration.read_bytes()
    version = int(migration.name.split("_")[0])
    description = migration.stem.split("_", 1)[1].replace("_", " ")
    checksum = hashlib.sha384(sql).hexdigest()
    ctx.stores.compose(
        "exec",
        "-T",
        "postgres",
        "psql",
        "-v",
        "ON_ERROR_STOP=1",
        "-q",
        "-1",
        "-U",
        ctx.stores.user,
        "-d",
        database,
        "-f",
        "-",
        stdin=sql,
    )
    ctx.stores.psql(
        database,
        (
            "INSERT INTO _sqlx_migrations "
            "(version, description, success, checksum, execution_time) "
            f"VALUES ({version}, '{description}', true, decode('{checksum}', 'hex'), 0)"
        ),
    )


def _trial_copy(ctx: Context, base: Deployment) -> Deployment:
    """A copy of the seeded stores: Postgres by template, ClickHouse table by table."""
    pg = ctx.pg_database(template=base.pg_database)
    ch = ctx.ch_database()
    for name, row in ctx.stores.ch_tables(base.ch_database).items():
        if "View" in row["engine"]:
            continue
        ctx.stores.ch(f"CREATE TABLE {ch}.{name} AS {base.ch_database}.{name}")
        ctx.stores.ch(f"INSERT INTO {ch}.{name} SELECT * FROM {base.ch_database}.{name}")
    for name, row in ctx.stores.ch_tables(base.ch_database).items():
        if "View" in row["engine"]:
            ddl = ctx.stores.ch(f"SHOW CREATE TABLE {base.ch_database}.{name} FORMAT TSVRaw")
            ctx.stores.ch(ddl.replace(f"{base.ch_database}.", f"{ch}."))
    return Deployment(ctx.stores, pg, ch, base.blob_url, master_key=base.master_key)


def _lock(
    ctx: Context, database: str, table: str, mode: str = "ACCESS EXCLUSIVE"
) -> Callable[[], None]:
    """A session holding an ACCESS EXCLUSIVE lock on `table`; the returned call
    ends that backend (killing `docker exec` alone would leave it holding)."""
    command = [
        *ctx.stores.lane.compose,
        "exec",
        "-T",
        "postgres",
        "psql",
        "-U",
        ctx.stores.user,
        "-d",
        database,
        "-c",
        f"BEGIN; LOCK TABLE {table} IN {mode} MODE; SELECT pg_sleep(600);",
    ]
    holder = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    query = (
        "SELECT l.pid FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE "
        f"c.relname = '{table}' AND l.granted AND l.mode = "
        f"'{mode.title().replace(' ', '')}Lock'"
    )
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        pids = ctx.stores.psql(database, query).split()
        if pids:
            backend = int(pids[0])

            def release(backend: int = backend) -> None:
                ctx.stores.psql(database, f"SELECT pg_terminate_backend({backend})")
                holder.wait(60)

            return release
        time.sleep(0.2)
    holder.kill()
    raise RuntimeError("the lock was not taken")


def _wait_blocked(ctx: Context, database: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        waiting = ctx.stores.psql(
            database,
            "SELECT count(*) FROM pg_stat_activity WHERE "
            f"datname = '{database}' AND wait_event_type = 'Lock'",
        ).strip()
        if waiting != "0":
            return True
        time.sleep(0.2)
    return False


def _pg_schema(ctx: Context, database: str) -> list[str]:
    rows = ctx.stores.psql(
        database,
        (
            "SELECT concat_ws('|', table_name, column_name, data_type, is_nullable, "
            "coalesce(column_default, '')) FROM information_schema.columns WHERE table_schema = "
            "'public' UNION ALL SELECT concat_ws('|', indexname, indexdef) FROM pg_indexes WHERE "
            "schemaname = 'public' UNION ALL SELECT concat_ws('|', conrelid::regclass::text, "
            "conname, pg_get_constraintdef(oid)) FROM pg_constraint WHERE connamespace = "
            "'public'::regnamespace UNION ALL "
            "SELECT version::text || '|' || encode(checksum, 'hex') "
            "FROM _sqlx_migrations"
        ),
    )
    return sorted(rows.splitlines())


def _ch_schema(ctx: Context, database: str) -> list[str]:
    out = ctx.stores.ch(
        "SELECT table, name, type, default_expression FROM system.columns WHERE "
        "database = currentDatabase() AND table <> 'orrery_schema_migrations' "
        "FORMAT TSV",
        database=database,
    )
    applied = ctx.stores.ch(
        "SELECT version, checksum FROM orrery_schema_migrations GROUP BY "
        "version, checksum FORMAT TSV",
        database=database,
    )
    return sorted(out.splitlines()) + sorted(applied.splitlines())


def dependencies(ctx: Context) -> dict[str, Any]:
    """U-09: which store client crates and toolchain differ between N-1 and N."""
    prev = ctx.prev
    watched = (
        "clickhouse",
        "sqlx",
        "sqlx-core",
        "sqlx-postgres",
        "object_store",
        "tokio",
        "hyper",
        "axum",
        "tonic",
        "prost",
        "serde_json",
        "zstd",
    )

    def versions(text: str) -> dict[str, list[str]]:
        found: dict[str, list[str]] = {}
        for block in text.split("[[package]]"):
            name = re.search(r'^name = "([^"]+)"', block, re.M)
            version = re.search(r'^version = "([^"]+)"', block, re.M)
            if name and version and name.group(1) in watched:
                found.setdefault(name.group(1), []).append(version.group(1))
        return found

    old = versions((prev.source / "Cargo.lock").read_text())
    new = versions((ctx.current.source / "Cargo.lock").read_text())
    changed = {
        k: {"previous": old.get(k), "current": new.get(k)}
        for k in watched
        if old.get(k) != new.get(k)
    }
    rust = subprocess.run(["rustc", "--version"], capture_output=True, text=True).stdout.strip()
    return {
        "previous": prev.label,
        "changed": changed,
        "rustc": rust,
        "verdict": "recorded",
        "note": "a changed crate is exercised by U-01/U-02 of the same revision pair",
    }


SKEW_EVALUATOR = """
def evaluate(run, example):
    return {"key": "length", "score": len(str(run["outputs"]))}
"""


def worker_skew(ctx: Context) -> dict[str, Any]:
    """U-10: worker N-1 under server N, and worker N under server N-1."""
    prev, cur = ctx.prev, ctx.current
    result: dict[str, Any] = {"previous": prev.label, "legs": {}}
    checks: dict[str, bool] = {}
    for leg, (server, worker) in {
        "server-N/worker-N-1": (cur, prev),
        "server-N-1/worker-N": (prev, cur),
    }.items():
        dep = ctx.deployment(tag=leg.replace("/", "-"))
        dep.extra["ORRERY_WORKER_COMMAND"] = worker.worker_command
        dep.extra["ORRERY_WORKER_LEASE_SECONDS"] = "10"
        dep.extra["ORRERY_LLM_ALLOWED_HOSTS"] = "127.0.0.1"
        process = ctx.start(dep, server, f"skew-{leg.replace('/', '-')}")
        entry: dict[str, Any] = {}
        status, evaluator = request(
            process.port,
            "/api/v1/evaluators",
            method="POST",
            body={
                "name": "skew-length",
                "kind": "code",
                "feedback_keys": ["length"],
                "config": {"source": SKEW_EVALUATOR, "timeout_seconds": 30},
            },
        )
        entry["evaluator_status"] = status
        if status == 501:
            # An N-1 from before online evaluation answers 501 (the P2 contract):
            # there is no job of the worker API to skew against.
            entry["not_applicable"] = "the server answers 501 for /api/v1/evaluators"
            process.stop()
            ctx.processes.remove(process)
            result["legs"][leg] = entry
            continue
        status, project = request(
            process.port, "/api/v1/projects", method="POST", body={"name": "skew"}
        )
        status, _ = request(
            process.port,
            "/api/v1/evaluator-rules",
            method="POST",
            body={
                "name": "skew-rule",
                "evaluator_id": evaluator["id"],
                "grace_seconds": 1,
                "target_kind": "project",
                "project_id": project["id"],
            },
        )
        entry["rule_status"] = status
        from .restore import Stub, _credential_test

        stub = Stub(ctx.lane.free_process_port())
        ctx.cleanups.append(stub.close)
        _, credential = request(
            process.port,
            "/api/v1/provider-credentials",
            method="POST",
            body={
                "name": "skew",
                "api_key": "sk-drill-" + uuid.uuid4().hex,
                "base_url": f"http://127.0.0.1:{stub.server.server_port}/v1",
                "default_model": "gpt-golden",
            },
        )
        entry["credential_check"] = _credential_test(process, credential["id"], through_worker=True)
        runs = _trace(process, "skew", 12)
        deadline = time.monotonic() + 300
        scored: set[str] = set()
        while time.monotonic() < deadline and len(scored) < len(runs):
            for run in runs:
                if run in scored:
                    continue
                status, page = request(process.port, f"/api/v1/feedback?run_id={run}&key=length")
                if status == 200 and page.get("items"):
                    scored.add(run)
            time.sleep(2)
        future = _future_job(ctx, dep)
        time.sleep(30)
        jobs = ctx.stores.pg_json(
            dep.pg_database,
            (
                "SELECT coalesce(json_agg(json_build_object('kind', kind, 'status', status, "
                "'attempts', attempts)), '[]'::json) FROM jobs"
            ),
        )
        entry.update(
            runs=len(runs),
            scored=len(scored),
            jobs={
                f"{j['kind']}:{j['status']}": sum(
                    1 for x in jobs if (x["kind"], x["status"]) == (j["kind"], j["status"])
                )
                for j in jobs
            },
            future_job=ctx.stores.pg_json(
                dep.pg_database,
                (
                    f"SELECT json_build_object('status', status, 'attempts', attempts) FROM jobs "
                    f"WHERE id = '{future}'"
                ),
            )
            if future
            else None,
        )
        process.stop()
        ctx.processes.remove(process)
        known = [j for j in jobs if j["kind"] != "future_kind"]
        checks[f"{leg}:every_run_scored"] = len(scored) == len(runs)
        checks[f"{leg}:credential_check_through_worker"] = (
            entry["credential_check"]["status"] == "succeeded"
        )
        checks[f"{leg}:every_job_terminal"] = all(
            j["status"] in ("succeeded", "failed", "cancelled") for j in known
        )
        checks[f"{leg}:unknown_kind_never_leased"] = bool(
            entry["future_job"] and entry["future_job"]["attempts"] == 0
        )
        result["legs"][leg] = entry
    if not checks:
        result["verdict"] = "not_applicable"
        return result
    return _verdict(result, checks)


def _trace(process: Process, project: str, count: int) -> list[str]:
    from langsmith import traceable, tracing_context

    client = corpus._client(process.endpoint)
    ids = []

    @traceable(name="answer")
    def answer(question: str) -> dict[str, str]:
        return {"answer": question * 2}

    with tracing_context(enabled=True, client=client, project_name=project):
        for index in range(count):
            run = uuid.uuid4()
            answer(f"q{index}", langsmith_extra={"run_id": run})
            ids.append(str(run))
    client.flush()
    return ids


def _future_job(ctx: Context, dep: Deployment) -> str | None:
    """A queued job of a kind no worker of either version knows (QUE-019), filed in
    the fairness group of a job the rule queued."""
    out = ctx.stores.psql(
        dep.pg_database,
        (
            "INSERT INTO jobs (workspace_id, kind, fairness_key, idempotency_key) "
            "SELECT workspace_id, 'future_kind', fairness_key, 'future-' || gen_random_uuid() "
            "FROM jobs LIMIT 1 RETURNING id"
        ),
    ).strip()
    return out.splitlines()[0] if out else None


def first_start(ctx: Context) -> dict[str, Any]:
    """U-11: 2 to 4 `--role all` processes at once on empty stores."""
    cur = ctx.current
    trials = []
    checks: dict[str, bool] = {}
    for count in (2, 3, 4):
        for index in range(ctx.options["trials"]):
            dep = ctx.deployment(tag=f"first-{count}-{index}", auth="api-key")
            dep.extra["ORRERY_BOOTSTRAP_API_KEY"] = bootstrap_key()
            processes = [
                dep.start(ctx.lane, cur, ctx.log(f"first-{count}-{index}-{n}"))
                for n in range(count)
            ]
            ctx.processes.extend(processes)
            ready: list[float | str] = []
            for process in processes:
                try:
                    ready.append(round(process.wait_ready(180), 3))
                except Exception as error:
                    ready.append(str(error))
            counts = ctx.stores.pg_json(
                dep.pg_database,
                (
                    "SELECT json_build_object("
                    "'organizations', (SELECT count(*) FROM organizations), "
                    "'default_workspaces', "
                    "(SELECT count(*) FROM workspaces WHERE name = 'default'), "
                    "'workspaces', (SELECT count(*) FROM workspaces), "
                    "'default_projects', (SELECT count(*) FROM projects WHERE name = 'default'), "
                    "'api_keys', (SELECT count(*) FROM api_keys), "
                    "'migration_rows', (SELECT count(*) FROM _sqlx_migrations), "
                    "'migration_versions', (SELECT count(DISTINCT version) FROM _sqlx_migrations))"
                ),
            )
            ch = ctx.stores.ch(
                "SELECT count(), uniqExact(version) FROM orrery_schema_migrations FORMAT TSV",
                database=dep.ch_database,
            ).split()
            counts["ch_migration_rows"], counts["ch_migration_versions"] = int(ch[0]), int(ch[1])
            for process in processes:
                process.stop()
                ctx.processes.remove(process)
            ok = (
                all(isinstance(r, float) for r in ready)
                and counts["organizations"] == 1
                and counts["default_workspaces"] == 1
                and counts["workspaces"] == 1
                and counts["default_projects"] == 1
                and counts["api_keys"] == 1
                and counts["migration_rows"] == counts["migration_versions"]
                and counts["ch_migration_rows"] == counts["ch_migration_versions"]
            )
            trials.append({"processes": count, "ready_seconds": ready, **counts, "ok": ok})
            checks[f"{count}x{index}"] = ok
    return _verdict({"trials": trials}, checks)


DRILLS = {
    "U-01": lambda ctx: upgrade(ctx, "U-01"),
    "U-02": lambda ctx: upgrade(ctx, "U-02"),
    "U-03": lambda ctx: upgrade(ctx, "U-03"),
    "U-04": lambda ctx: upgrade(ctx, "U-04"),
    "U-05": rolling,
    "U-06": downgrade,
    "U-07": crash_migration,
    "U-09": dependencies,
    "U-10": worker_skew,
    "U-11": first_start,
}


def revision_note(rev: str) -> str:
    return git("log", "-1", "--format=%h %ad %s", "--date=short", rev)
