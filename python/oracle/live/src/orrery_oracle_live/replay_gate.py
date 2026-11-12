"""Replay workspaces of the archive into a fresh database and compare them by digest.

Spec: data-model 8.4 (replay rule, deletes on replay); campaign IO 6 (R1-R3), 10.5
item 4. `orrery replay` runs once per workspace, many at a time (parallel
per-workspace replay), into a fresh ClickHouse database migrated once beforehand. Each
workspace's live and replayed rows are compared table by table by a SHA-256 over the
sorted JSON rows: `run_events` as stored, `feedback_v2` and `run_attachments` after
`FINAL` (replacing tables merge whenever ClickHouse chooses), and `runs_merged`, the
merged state every read serves. The expected replay is the live state minus what
data-model 8.4 says a replay omits: the runs of a project deleted since (a record
naming it is refused, its run's updates are dropped) and the runs whose name resolved
to a project renamed since (`expect_dropped`). Feedback survives either way. With
`--reads`, an `api` server on the replayed database answers `GET /api/v1/runs/{id}`
for every run expected back, compared with the live server's answer (R3).
"""

import argparse
import base64
import concurrent.futures
import gzip
import hashlib
import json
import random
import re
import secrets
import subprocess
import time
from pathlib import Path
from typing import Any
from uuid import UUID

import httpx

from .stack import BASE, CLICKHOUSE_PORT, LAST, ROOT, STATE, environment

TABLES = ("run_events", "feedback_v2", "run_attachments", "runs_merged")


def clickhouse(query: str, **parameters: str) -> str:
    """The admin connection of the owned stack (fake local credentials)."""
    response = httpx.post(
        f"http://127.0.0.1:{CLICKHOUSE_PORT}/",
        params={
            "output_format_json_quote_64bit_integers": "0",
            **{"param_" + key: value for key, value in parameters.items()},
        },
        content=query,
        auth=("orrery", "orrery-dev"),
        timeout=600,
    )
    response.raise_for_status()
    return response.text


POINTER = re.compile(r"^(orrery-blob:v1:[0-9]+:[0-9a-f]{64}):.*$")


def comparable(line: str) -> str:
    """A row with each payload pointer's blob key left out: a replay into fresh tables
    writes its offloaded payloads under `replays/{replay_id}/` (data-model 8.3), so only
    the size and BLAKE3 of the pointer must agree."""
    row = json.loads(line)
    for key, value in row.items():
        if key.endswith("_ref") and isinstance(value, str):
            row[key] = POINTER.sub(r"\1", value)
    return json.dumps(row, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def rows(database: str, table: str, workspace: str) -> list[str]:
    if table == "runs_merged":
        source = f"{database}.runs_merged(workspace_id = {{w:UUID}})"
        where = ""
    else:
        final = " FINAL" if table in ("feedback_v2", "run_attachments") else ""
        source = f"{database}.{table}{final}"
        where = " WHERE workspace_id = {w:UUID}"
    text = clickhouse(f"SELECT * FROM {source}{where} FORMAT JSONEachRow", w=workspace)
    return sorted(comparable(line) for line in text.split("\n") if line)


def digest(lines: list[str]) -> str:
    return hashlib.sha256("\n".join(lines).encode()).hexdigest()


def projects(workspace: str) -> dict[str, tuple[str, bool]]:
    """The workspace's projects as the metadata store, which replay reads, holds them:
    id to (current name, deleted)."""
    out = subprocess.run(
        [
            "docker",
            "exec",
            "-i",
            environment()["COMPOSE_PROJECT_NAME"] + "-postgres-1",
            "psql",
            "-U",
            "orrery",
            "-d",
            "orrery",
            "-At",
            "-c",
            "SELECT id, deleted_at IS NOT NULL, name FROM projects WHERE workspace_id = '"
            + str(UUID(workspace))
            + "'",
        ],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    result: dict[str, tuple[str, bool]] = {}
    for line in out.splitlines():
        if line.strip():
            identity, deleted, name = line.split("|", 2)
            result[identity] = (name, deleted == "t")
    return result


def expectation(
    live: dict[str, list[str]], known: dict[str, tuple[str, bool]]
) -> tuple[dict[str, list[str]], set[str]]:
    """The live rows data-model 8.4 says a replay reproduces, and the runs it changes.

    A record naming a project deleted since is refused with its run's updates. The
    lockstep's lifecycle runs named `before` named their project by a name it lost to a
    rename (`<name>-renamed` now) or a delete afterwards: a renamed project's old name
    resolves to the later project that took it, when there is one, else nothing."""
    deleted = {identity for identity, (_, gone) in known.items() if gone}
    live_by_name = {name: identity for identity, (name, gone) in known.items() if not gone}
    moved: dict[str, str | None] = {}
    for line in live["run_events"]:
        row = json.loads(line)
        if row.get("name") != "before" or row.get("run_type") != "chain":
            continue
        name, gone = known.get(row["project_id"], ("", True))
        if not gone and name.endswith("-renamed"):
            moved[row["run_id"]] = live_by_name.get(name.removesuffix("-renamed"))
    gone_runs = {
        json.loads(line)["run_id"]
        for line in live["run_events"]
        if json.loads(line)["project_id"] in deleted
    } | {run for run, target in moved.items() if target is None}

    def adjust(line: str) -> str | None:
        row = json.loads(line)
        if row.get("run_id") in gone_runs or row.get("project_id") in deleted:
            return None
        target = moved.get(str(row.get("run_id")))
        if target is not None and "project_id" in row:
            row["project_id"] = target
            return json.dumps(row, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        return line

    expected = dict(live)
    for table in ("run_events", "run_attachments", "runs_merged"):
        adjusted = [adjust(line) for line in live[table]]
        expected[table] = sorted(line for line in adjusted if line is not None)
    return expected, gone_runs | set(moved)


def replay_env(database: str, blobs: Path) -> dict[str, str]:
    env = environment()
    env["ORRERY_CLICKHOUSE_DATABASE"] = database
    env["ORRERY_BLOB_URL"] = "file://" + str(blobs.resolve())
    env["ORRERY_MIGRATE"] = "false"
    # Archived runs may have started long ago (the real-traffic corpus): a century.
    env["ORRERY_INGEST_MAX_START_AGE_DAYS"] = str(100 * 365)
    return env


def replay(database: str, blobs: Path, chunk: list[str], log: Path) -> list[dict[str, Any]]:
    """One `orrery replay` of the workspaces of `chunk`, each replayed on its own (a
    process loads every model price row once, which dominates a small replay)."""
    started = time.monotonic()
    command = [str(ROOT / "target/debug/orrery"), "replay"]
    for workspace in chunk:
        command += ["--workspace", workspace]
    result = subprocess.run(
        command,
        cwd=ROOT,
        env=replay_env(database, blobs),
        capture_output=True,
        text=True,
        check=False,
    )
    with log.open("a") as handle:
        handle.write(json.dumps({"workspaces": chunk, "exit": result.returncode}) + "\n")
        handle.write(result.stderr[-4000:] + "\n")
    reports: dict[str, Any] = {}
    if result.returncode == 0:
        reports = json.loads(result.stdout)["workspaces"]
    seconds = time.monotonic() - started
    return [
        {
            "workspace": workspace,
            "exit": result.returncode,
            "seconds": seconds,
            "report": reports.get(workspace),
        }
        for workspace in chunk
    ]


def replay_whole(database: str, blobs: Path, log: Path) -> list[dict[str, Any]]:
    """The product's own path: one `orrery replay` of every workspace of the archive."""
    started = time.monotonic()
    result = subprocess.run(
        [str(ROOT / "target/debug/orrery"), "replay"],
        cwd=ROOT,
        env=replay_env(database, blobs),
        capture_output=True,
        text=True,
        check=False,
    )
    log.write_text(result.stderr[-20000:] + "\n")
    if result.returncode != 0:
        return [{"workspace": "*", "exit": result.returncode, "seconds": 0, "report": None}]
    reports = json.loads(result.stdout)["workspaces"]
    seconds = time.monotonic() - started
    return [
        {"workspace": workspace, "exit": 0, "seconds": seconds, "report": report}
        for workspace, report in reports.items()
    ]


def compare(database: str, workspace: str) -> dict[str, Any]:
    live = {table: rows("orrery", table, workspace) for table in TABLES}
    expected, changed = expectation(live, projects(workspace))
    replayed = {table: rows(database, table, workspace) for table in TABLES}
    result: dict[str, Any] = {"workspace": workspace, "tables": {}}
    for table in TABLES:
        exp, got = expected[table], replayed[table]
        entry: dict[str, Any] = {
            "live_rows": len(live[table]),
            "expected_rows": len(exp),
            "replayed_rows": len(got),
            "live_sha256": digest(live[table]),
            "expected_sha256": digest(exp),
            "replayed_sha256": digest(got),
            "equal": digest(exp) == digest(got),
        }
        if not entry["equal"]:
            missing, extra = sorted(set(exp) - set(got)), sorted(set(got) - set(exp))
            entry["missing"] = missing[:5]
            entry["extra"] = extra[:5]
            entry["missing_count"], entry["extra_count"] = len(missing), len(extra)
        result["tables"][table] = entry
    result["equal"] = all(entry["equal"] for entry in result["tables"].values())
    result["omitted_by_contract"] = {
        table: len(live[table]) - len(expected[table]) for table in TABLES
    }
    result["changed_by_contract"] = sorted(changed)
    return result


def reads(
    database: str, live: str, replica: str, workspace: str, changed: set[str]
) -> dict[str, Any]:
    """R3: every run the replay holds reads the same through both servers, except the
    runs the contract moves or drops (that it holds exactly the expected runs is the
    digest's part)."""
    run_ids = sorted(
        {json.loads(line)["run_id"] for line in rows(database, "runs_merged", workspace)} - changed
    )
    headers = {"x-workspace-id": workspace}
    differ: list[str] = []
    live_bodies, replica_bodies = [], []
    with httpx.Client(trust_env=False, timeout=30) as client:
        for run in run_ids:
            a = client.get(f"{live}/api/v1/runs/{run}", headers=headers)
            b = client.get(f"{replica}/api/v1/runs/{run}", headers=headers)
            if a.status_code == 404 and b.status_code == 404:
                continue
            live_bodies.append(f"{a.status_code} {a.text}")
            replica_bodies.append(f"{b.status_code} {b.text}")
            if (a.status_code, a.text) != (b.status_code, b.text):
                differ.append(run)
    return {
        "runs": len(run_ids),
        "compared": len(live_bodies),
        "live_sha256": digest(live_bodies),
        "replica_sha256": digest(replica_bodies),
        "equal": not differ,
        "differ": differ[:5],
    }


def total(values: list[Any]) -> Any:
    """Sum replay counts; a count kept per reason sums per reason."""
    if any(isinstance(value, dict) for value in values):
        result: dict[str, int] = {}
        for value in values:
            for key, count in (value or {}).items():
                result[key] = result.get(key, 0) + int(count)
        return result
    return sum(int(value or 0) for value in values)


SETUP = ("/api/v1/workspaces", "/api/v1/projects")


def tracing_sequences(directory: Path) -> list[tuple[str, list[str]]]:
    """Each completed lockstep sequence under a volume or run directory, with the
    workspaces its ledger wrote to; a sequence that sent nothing but its setup is not
    a completed one. A ledger may be gzip-compressed (`ledger.jsonl.gz`)."""
    result = []
    ledgers = [
        *directory.rglob("sequence-*/ledger.jsonl"),
        *directory.rglob("sequence-*/ledger.jsonl.gz"),
    ]
    for ledger in sorted(ledgers):
        workspaces: list[str] = []
        sent = False
        raw = ledger.read_bytes()
        text = (gzip.decompress(raw) if ledger.suffix == ".gz" else raw).decode()
        for line in text.splitlines():
            record = json.loads(line)
            if record.get("kind") != "request":
                continue
            data = record["data"]
            if data.get("workspace") and data["workspace"] not in workspaces:
                workspaces.append(data["workspace"])
            sent = sent or not str(data.get("path", "")).startswith(SETUP)
        if sent and workspaces:
            result.append((str(ledger.parent), workspaces))
    return result


def domain_sequences(summary: Path) -> list[tuple[str, list[str]]]:
    """Each sequence a domain runner's summary records, with its workspace."""
    body = json.loads(summary.read_text())
    return [
        (f"{body['machine']}:{record['seed']}", [record["workspace"]])
        for record in body["sequences"]
        if record.get("workspace")
    ]


def sample_sequences(
    tracing: list[Path], domains: list[Path], fraction: float, minimum: int, seed: int
) -> tuple[list[tuple[str, list[str]]], int]:
    """A seeded sample of `fraction` of every generated sequence, at least `minimum`."""
    sequences = [s for d in tracing for s in tracing_sequences(d)]
    sequences += [s for d in domains for s in domain_sequences(d)]
    size = min(len(sequences), max(minimum, int(len(sequences) * fraction + 0.999999)))
    return sorted(random.Random(seed).sample(sequences, size)), len(sequences)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--blobs", type=Path, default=STATE / "blobs")
    parser.add_argument("--workspaces", type=Path, help="one workspace id per line")
    parser.add_argument("--all", action="store_true", help="every workspace of the archive")
    parser.add_argument("--sample", type=int, help="seeded sample of that many workspaces")
    parser.add_argument(
        "--tracing",
        type=Path,
        action="append",
        default=[],
        help="lockstep run directories",
    )
    parser.add_argument(
        "--domain",
        type=Path,
        action="append",
        default=[],
        help="domain runner summaries",
    )
    parser.add_argument("--fraction", type=float, default=0.01)
    parser.add_argument("--minimum", type=int, default=500)
    parser.add_argument("--seed", type=int, default=2026111100)
    parser.add_argument("--database", required=True)
    parser.add_argument("--parallel", type=int, default=16)
    parser.add_argument(
        "--chunk", type=int, default=1, help="workspaces each `orrery replay` process replays"
    )
    parser.add_argument(
        "--whole",
        action="store_true",
        help="one `orrery replay` of the whole archive instead of one per workspace",
    )
    parser.add_argument("--reads", help="live server, compared with an api server on the replica")
    parser.add_argument("--reads-port", type=int, default=BASE + 800)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not args.database.startswith("replay_") or not args.database.isidentifier():
        parser.error("the replay database must be a fresh replay_* database")
    if clickhouse(f"EXISTS DATABASE {args.database}").strip() == "1":
        parser.error("the replay database exists: replays go to fresh tables")
    archive = args.blobs / "archive/v1"
    sampled: list[tuple[str, list[str]]] = []
    population = 0
    if args.tracing or args.domain:
        sampled, population = sample_sequences(
            args.tracing, args.domain, args.fraction, args.minimum, args.seed
        )
        workspaces = sorted({w for _, group in sampled for w in group})
    elif args.workspaces:
        workspaces = [w.strip() for w in args.workspaces.read_text().splitlines() if w.strip()]
    else:
        workspaces = sorted(path.name for path in archive.iterdir() if path.is_dir())
        if args.sample:
            workspaces = sorted(random.Random(args.seed).sample(workspaces, args.sample))
        elif not args.all:
            parser.error("name --workspaces, --sample or --all")
    for workspace in workspaces:
        UUID(workspace)
    args.output.mkdir(parents=True, exist_ok=True)
    (args.output / "workspaces.txt").write_text("\n".join(workspaces) + "\n")
    if sampled:
        (args.output / "sequences.json").write_text(
            json.dumps({"population": population, "sampled": sampled}, indent=1) + "\n"
        )
    env = replay_env(args.database, args.blobs)
    subprocess.run(
        [str(ROOT / "target/debug/orrery"), "migrate"],
        cwd=ROOT,
        env={**env, "ORRERY_MIGRATE": "true"},
        check=True,
        capture_output=True,
    )
    started = time.monotonic()
    log = args.output / "replay.log"
    if args.whole:
        if not args.all:
            parser.error("--whole replays the whole archive: name --all")
        replays = replay_whole(args.database, args.blobs, log)
    else:
        chunks = [workspaces[i : i + args.chunk] for i in range(0, len(workspaces), args.chunk)]
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.parallel) as pool:
            replays = [
                result
                for results in pool.map(lambda c: replay(args.database, args.blobs, c, log), chunks)
                for result in results
            ]
    replay_seconds = time.monotonic() - started
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        comparisons = list(pool.map(lambda w: compare(args.database, w), workspaces))
    (args.output / "replays.json").write_text(json.dumps(replays, indent=1) + "\n")
    (args.output / "comparisons.json").write_text(json.dumps(comparisons, indent=1) + "\n")
    changes = {c["workspace"]: set(c["changed_by_contract"]) for c in comparisons}
    read_results: list[dict[str, Any]] = []
    if args.reads:
        port = args.reads_port
        if not BASE <= port <= LAST:
            parser.error("reads port outside this lane")
        with (args.output / "replica.log").open("ab") as handle:
            server = subprocess.Popen(
                [str(ROOT / "target/debug/orrery"), "--role", "api"],
                cwd=ROOT,
                env={
                    **env,
                    **environment(port, BASE + 801),
                    "ORRERY_CLICKHOUSE_DATABASE": args.database,
                    "ORRERY_BLOB_URL": env["ORRERY_BLOB_URL"],
                    "ORRERY_MIGRATE": "false",
                    "ORRERY_ROLE": "api",
                    # The api role needs one; this process signs nothing the check reads.
                    "ORRERY_URL_SIGNING_KEY": base64.b64encode(secrets.token_bytes(32)).decode(),
                },
                stdout=handle,
                stderr=handle,
                start_new_session=True,
            )
        try:
            replica = f"http://127.0.0.1:{port}"
            for _ in range(120):
                if server.poll() is not None:
                    raise RuntimeError("the replica server exited; see replica.log")
                try:
                    if httpx.get(replica + "/readyz", timeout=2).status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                time.sleep(0.5)
            else:
                raise RuntimeError("the replica server never became ready")
            with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
                read_results = list(
                    pool.map(
                        lambda w: {
                            "workspace": w,
                            **reads(args.database, args.reads, replica, w, changes[w]),
                        },
                        workspaces,
                    )
                )
        finally:
            server.terminate()
            server.wait(timeout=60)
    summary = {
        "database": args.database,
        "blobs": str(args.blobs),
        "workspaces": len(workspaces),
        "sequences_sampled": len(sampled),
        "sequence_population": population,
        "parallel": 1 if args.whole else args.parallel,
        "mode": "whole archive, one process"
        if args.whole
        else f"{args.parallel} processes at once, {args.chunk} workspace(s) each",
        "replay_seconds": replay_seconds,
        "replay_failures": [r for r in replays if r["exit"] != 0],
        **{
            name: total([(r["report"] or {}).get(name, 0) for r in replays])
            for name in (
                "segments",
                "records",
                "written",
                "duplicates",
                "skipped",
                "failed",
            )
        },
        "equal": sum(c["equal"] for c in comparisons),
        "unequal": [c for c in comparisons if not c["equal"]],
        "omitted_by_contract": {
            table: sum(c["omitted_by_contract"][table] for c in comparisons) for table in TABLES
        },
        "rows": {
            table: sum(c["tables"][table]["replayed_rows"] for c in comparisons) for table in TABLES
        },
        "reads": {
            "workspaces": len(read_results),
            "compared": sum(r["compared"] for r in read_results),
            "unequal": [r for r in read_results if not r["equal"]],
        }
        if args.reads
        else None,
    }
    (args.output / "replays.json").write_text(json.dumps(replays, indent=1) + "\n")
    (args.output / "comparisons.json").write_text(json.dumps(comparisons, indent=1) + "\n")
    (args.output / "reads.json").write_text(json.dumps(read_results, indent=1) + "\n")
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({k: v for k, v in summary.items() if k != "unequal"}, indent=2))
    if (
        summary["replay_failures"]
        or summary["unequal"]
        or (args.reads and summary["reads"]["unequal"])
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
