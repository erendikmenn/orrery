"""The lane's ClickHouse, Postgres and S3 containers, and per-drill databases.

Each drill gets databases of its own (`orrery_dr_<hex>`) on the lane's stores and
drops them at the end; only volume drills recreate the containers. Credentials are
the fake local-dev values of `deploy/.env.example`.
"""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import time
import uuid
from pathlib import Path
from typing import Any

from .lane import ROOT, Lane, base_env, wait_for_stack_slot

STEP_TIMEOUT = 900
IDENTIFIER = re.compile(r"[a-z_][a-z0-9_]{0,62}")


class StoreError(RuntimeError):
    """A failed store step; the message is fixed text plus the exit status."""


def identifier(name: str) -> str:
    if not IDENTIFIER.fullmatch(name):
        raise ValueError("unsafe identifier")
    return name


class Stores:
    def __init__(self, lane: Lane) -> None:
        self.lane = lane
        self.user = lane.settings.get("ORRERY_POSTGRES_USER", "orrery")
        self.ch_user = lane.settings.get("ORRERY_CLICKHOUSE_USER", "orrery")
        self.ch_password = lane.settings.get("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev")
        self.pg_password = lane.settings.get("ORRERY_POSTGRES_PASSWORD", "orrery-dev")
        self.bucket = lane.settings.get("ORRERY_S3_BUCKET", "orrery-test")
        self.compose_files: list[str] = []

    # -- containers ---------------------------------------------------------

    def compose(
        self,
        *args: str,
        timeout: float = STEP_TIMEOUT,
        stdin: bytes | None = None,
        check: bool = True,
    ) -> subprocess.CompletedProcess[bytes]:
        command = list(self.lane.compose)
        for extra in self.compose_files:
            command += ["-f", extra]
        result = subprocess.run(
            [*command, *args],
            cwd=ROOT,
            env=base_env(),
            input=stdin,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        if check and result.returncode:
            words = " ".join(a for a in args[:3] if re.fullmatch(r"[a-z-]+", a))
            raise StoreError(f"compose {words} exited {result.returncode}")
        return result

    def up(self) -> float:
        wait_for_stack_slot(self.lane.project)
        started = time.monotonic()
        self.compose("up", "-d", "--wait")
        return time.monotonic() - started

    def down(self, volumes: bool = True) -> None:
        self.compose("down", *(["--volumes"] if volumes else []), "--remove-orphans")

    def container(self, service: str) -> str:
        return self.compose("ps", "-q", service).stdout.decode().strip()

    # -- SQL ----------------------------------------------------------------

    def psql(self, database: str, sql: str, *, timeout: float = STEP_TIMEOUT) -> str:
        result = self.compose(
            "exec",
            "-T",
            "postgres",
            "psql",
            "-v",
            "ON_ERROR_STOP=1",
            "-q",
            "-At",
            "-U",
            self.user,
            "-d",
            identifier(database),
            "-c",
            sql,
            timeout=timeout,
            check=False,
        )
        if result.returncode:
            raise StoreError(f"psql exited {result.returncode}")
        return result.stdout.decode()

    def pg_json(self, database: str, sql: str) -> Any:
        out = self.psql(database, sql).strip()
        return json.loads(out) if out else None

    def ch(self, sql: str, *, database: str | None = None, timeout: float = STEP_TIMEOUT) -> str:
        args = [
            "exec",
            "-T",
            "clickhouse",
            "clickhouse-client",
            "--user",
            self.ch_user,
            "--password",
            self.ch_password,
        ]
        if database:
            args += ["--database", identifier(database)]
        result = self.compose(*args, "--query", sql, timeout=timeout, check=False)
        if result.returncode:
            raise StoreError(f"clickhouse-client exited {result.returncode}")
        # Binary columns (hashes, compressed bodies) are not UTF-8; keep their bytes.
        return result.stdout.decode(errors="surrogateescape")

    def pg_url(self, database: str) -> str:
        port = self.lane.port("ORRERY_POSTGRES_PORT")
        return f"postgres://{self.user}:{self.pg_password}@127.0.0.1:{port}/{identifier(database)}"

    @property
    def ch_url(self) -> str:
        return f"http://127.0.0.1:{self.lane.port('ORRERY_CLICKHOUSE_HTTP_PORT')}"

    @property
    def s3_endpoint(self) -> str:
        return f"http://127.0.0.1:{self.lane.port('ORRERY_S3_PORT')}"

    def new_names(self, prefix: str = "orrery_dr") -> str:
        return identifier(f"{prefix}_{uuid.uuid4().hex[:16]}")

    def create_pg(self, name: str, template: str | None = None) -> None:
        clause = f" TEMPLATE {identifier(template)}" if template else ""
        self.psql("postgres", f"CREATE DATABASE {identifier(name)}{clause}")

    def drop_pg(self, name: str) -> None:
        self.psql("postgres", f"DROP DATABASE IF EXISTS {identifier(name)} WITH (FORCE)")

    def create_ch(self, name: str) -> None:
        self.ch(f"CREATE DATABASE IF NOT EXISTS {identifier(name)}")

    def drop_ch(self, name: str) -> None:
        self.ch(f"DROP DATABASE IF EXISTS {identifier(name)} SYNC")

    # -- digests ------------------------------------------------------------

    def pg_tables(self, database: str) -> dict[str, list[str]]:
        rows = self.pg_json(
            database,
            "SELECT coalesce(json_object_agg(table_name, cols), '{}'::json) FROM ("
            " SELECT table_name, json_agg(column_name::text ORDER BY ordinal_position) AS cols"
            " FROM information_schema.columns WHERE table_schema = 'public'"
            " GROUP BY table_name) t",
        )
        return {str(k): list(v) for k, v in (rows or {}).items()}

    def pg_rows(self, database: str) -> dict[str, dict[str, Any]]:
        """Every public table's rows as JSON objects (row_to_json keeps SQL spelling)."""
        result: dict[str, dict[str, Any]] = {}
        for table, columns in sorted(self.pg_tables(database).items()):
            rows = self.pg_json(
                database,
                "SELECT coalesce(json_agg(row_to_json(t)::text), '[]'::json) "
                f'FROM "{identifier(table)}" t',
            )
            result[table] = {"columns": columns, "rows": [json.loads(r) for r in rows]}
        return result

    def ch_tables(self, database: str) -> dict[str, dict[str, Any]]:
        out = self.ch(
            "SELECT name, engine FROM system.tables WHERE database = currentDatabase() "
            "FORMAT JSONEachRow",
            database=database,
        )
        return {row["name"]: row for row in map(json.loads, out.splitlines())}

    def ch_rows(
        self, database: str, columns: dict[str, list[str]] | None = None
    ) -> dict[str, dict[str, Any]]:
        """Each base table's rows (no views, unmerged parts as stored) as one hash per
        row over `columns[table]` (default: all of its columns now). Payload columns
        hold arbitrary bytes, so rows are hashed in ClickHouse, never shipped as text.
        """
        result: dict[str, dict[str, Any]] = {}
        for name, row in sorted(self.ch_tables(database).items()):
            if "View" in row["engine"]:
                continue
            present = self.ch(
                "SELECT name FROM system.columns WHERE database = currentDatabase() "
                f"AND table = '{identifier(name)}' ORDER BY position FORMAT TSV",
                database=database,
            ).split()
            chosen = [c for c in (columns or {}).get(name, present) if c in present]
            listed = ", ".join(f"`{identifier(c)}`" for c in chosen)
            out = self.ch(
                f"SELECT toString(cityHash64(tuple({listed}))) FROM {identifier(name)} FORMAT TSV",
                database=database,
            )
            result[name] = {"columns": present, "hashed": chosen, "hashes": sorted(out.split())}
        return result

    def parts(self, database: str) -> dict[str, list[str]]:
        out = self.ch(
            "SELECT table, name FROM system.parts WHERE database = currentDatabase() AND active "
            "ORDER BY table, name FORMAT JSONEachRow",
            database=database,
        )
        result: dict[str, list[str]] = {}
        for row in map(json.loads, out.splitlines()):
            result.setdefault(row["table"], []).append(row["name"])
        return result


def row_key(row: dict[str, Any], columns: list[str]) -> str:
    return json.dumps({c: row.get(c) for c in columns}, sort_keys=True, separators=(",", ":"))


def compare_rows(
    before: dict[str, dict[str, Any]],
    after: dict[str, dict[str, Any]],
    *,
    superset_tables: frozenset[str] = frozenset(),
) -> dict[str, Any]:
    """Row multisets on the columns both sides have.

    A table must be equal, or (for `superset_tables`, where a running server adds
    rows of its own) hold every earlier row. Tables and columns only `after` has are
    additions; a table or column `after` lost is a removal.
    """
    report: dict[str, Any] = {
        "tables": {},
        "added_tables": sorted(set(after) - set(before)),
        "removed_tables": sorted(set(before) - set(after)),
    }
    equal = not report["removed_tables"]
    for table in sorted(set(before) & set(after)):
        old, new = before[table], after[table]
        common = [c for c in old["columns"] if c in new["columns"]]
        if "hashes" in old:
            # Hashed rows compare only over the same column list.
            if old["hashed"] != new["hashed"]:
                raise ValueError(f"{table}: rows hashed over different columns")
            old_keys, new_keys = old["hashes"], new["hashes"]
        else:
            old_keys = sorted(row_key(r, common) for r in old["rows"])
            new_keys = sorted(row_key(r, common) for r in new["rows"])
        entry: dict[str, Any] = {
            "rows_before": len(old_keys),
            "rows_after": len(new_keys),
            "added_columns": [c for c in new["columns"] if c not in old["columns"]],
            "removed_columns": [c for c in old["columns"] if c not in new["columns"]],
            "sha256_before": hashlib.sha256("\n".join(old_keys).encode()).hexdigest(),
            "sha256_after": hashlib.sha256("\n".join(new_keys).encode()).hexdigest(),
        }
        if old_keys == new_keys:
            entry["verdict"] = "equal"
        else:
            missing = _multiset_minus(old_keys, new_keys)
            entry["missing_rows"] = len(missing)
            entry["missing_sample"] = [k if "hashes" in old else json.loads(k) for k in missing[:3]]
            if not missing and table in superset_tables:
                entry["verdict"] = "superset"
            else:
                entry["verdict"] = "differs"
                equal = False
        if entry["removed_columns"]:
            equal = False
        report["tables"][table] = entry
    report["equal"] = equal
    return report


def _multiset_minus(a: list[str], b: list[str]) -> list[str]:
    counts: dict[str, int] = {}
    for key in b:
        counts[key] = counts.get(key, 0) + 1
    missing = []
    for key in a:
        if counts.get(key, 0):
            counts[key] -= 1
        else:
            missing.append(key)
    return missing


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True, default=str) + "\n")
