"""Process-level acceptance on real binaries: first start, kill, restart, roles.

CFG-002/017/019, FAM-005 and OPS-013/014. Every test owns fresh databases and a
blob directory, so a killed process can only affect its own evidence.
"""

from __future__ import annotations

import base64
import json
import os
import signal
import subprocess
import threading
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import grpc  # type: ignore[import-untyped]
import httpx
import pytest

from orrery_e2e.secrets import SecretText
from security.stack import Tenant, uid
from security.test_limits import run_body
from security.topology import Process, Topology, headers
from security.wire import request_head, two_writes

ROOT = Path(__file__).resolve().parents[2]
MIGRATIONS = ROOT / "crates"
EXPORT = "/opentelemetry.proto.collector.trace.v1.TraceService/Export"


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Topology()
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


def read_run(api: Process, tenant: Tenant, http: httpx.Client, run_id: str) -> httpx.Response:
    return http.get(f"{api.url}/api/v1/runs/{run_id}", headers=headers(tenant))


def value(payload: dict[str, Any] | None) -> Any:
    return payload["value"] if payload else None


class Ledger:
    """What the client knows: each attempt is acknowledged, refused or unknown."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.acknowledged: list[list[dict[str, Any]]] = []
        self.unacknowledged: list[list[dict[str, Any]]] = []
        self.statuses: dict[int, int] = {}

    def record(self, batch: list[dict[str, Any]], status: int | None) -> None:
        with self.lock:
            if status is not None:
                self.statuses[status] = self.statuses.get(status, 0) + 1
            (self.acknowledged if status == 202 else self.unacknowledged).append(batch)


def storm(
    process: Process,
    tenant: Tenant,
    ledger: Ledger,
    stop: threading.Event,
    *,
    size: int,
    project: str,
) -> None:
    """One writer: batches of ``size`` creates in a tight loop until told to stop."""
    with httpx.Client(timeout=30, trust_env=False) as http:
        while not stop.is_set():
            batch = [{**run_body(), "session_name": project} for _ in range(size)]
            for run in batch:
                run["inputs"] = {"marker": run["id"]}
            try:
                response = http.post(
                    process.url + "/langsmith/runs/batch",
                    json={"post": batch},
                    headers=headers(tenant),
                )
            except httpx.TransportError:
                ledger.record(batch, None)
                time.sleep(0.01)
                continue
            ledger.record(batch, response.status_code)


def read_many(
    http: httpx.Client, ingest: Process, tenant: Tenant, identifiers: list[str]
) -> dict[str, dict[str, Any]]:
    """The runs of these ids through the SDK's read, a full page at a time.

    The `/langsmith/runs` group, reads included, belongs to the ingest role.
    """
    found: dict[str, dict[str, Any]] = {}
    for start in range(0, len(identifiers), 100):
        response = http.post(
            ingest.url + "/langsmith/runs/query",
            json={"id": identifiers[start : start + 100]},
            headers=headers(tenant),
        )
        assert response.status_code == 200
        found.update({run["id"]: run for run in response.json()["runs"]})
    return found


def assert_durable(topology: Topology, ingest: Process, tenant: Tenant, ledger: Ledger) -> None:
    """Every acknowledged run reads back whole, unacknowledged requests are all or nothing."""
    archived = b"\n".join(body for _, body in topology.archive_bodies())
    acknowledged = [run for batch in ledger.acknowledged for run in batch]
    with httpx.Client(timeout=60, trust_env=False) as http:
        stored = read_many(http, ingest, tenant, [run["id"] for run in acknowledged])
        for run in acknowledged:
            assert run["id"] in stored, ("acknowledged run lost", run["id"])
            assert stored[run["id"]]["inputs"] == run["inputs"]
            assert run["id"].encode() in archived, ("acknowledged run not archived", run["id"])
        for batch in ledger.unacknowledged:
            found = read_many(http, ingest, tenant, [run["id"] for run in batch])
            assert len(found) in (0, len(batch)), ("partly stored request", len(found), len(batch))
            for run in batch:
                if run["id"] in found:
                    assert found[run["id"]]["inputs"] == run["inputs"]


@pytest.mark.parametrize("schema", ["empty", "migrated"])
def test_cfg019_processes_started_together_create_one_tenant_and_all_become_ready(
    topology: Topology, schema: str
) -> None:
    secret = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip("=")
    key = SecretText("orr_abcdefgh2345_" + secret)
    env = {"ORRERY_BOOTSTRAP_API_KEY": key}
    if schema == "migrated":
        # Migrations serialize the start; without them every bootstrap races at once.
        subprocess.run(
            [str(topology.binary), "migrate"], env=topology.env, cwd=ROOT, check=True, timeout=60
        )
    processes = [topology.spawn("all", migrate=True, env=env, wait=False) for _ in range(4)]
    for process in processes:
        topology.wait_ready(process)

    def counts() -> dict[str, int]:
        return {
            table: int(topology.sql(f"SELECT count(*) FROM {table}"))
            for table in ("organizations", "workspaces", "projects", "api_keys")
        }

    assert counts() == {"organizations": 1, "workspaces": 1, "projects": 1, "api_keys": 1}
    names = topology.sql(
        "SELECT json_build_array(o.name, w.name, p.name) FROM organizations o "
        "JOIN workspaces w ON w.organization_id=o.id JOIN projects p ON p.workspace_id=w.id"
    )
    assert names == ["default", "default", "default"]
    postgres = topology.sql(
        "SELECT json_agg(n ORDER BY v) FROM (SELECT version v, count(*) n FROM _sqlx_migrations "
        "GROUP BY version) q"
    )
    files = sorted(MIGRATIONS.glob("orrery-meta/migrations/*.sql"))
    assert postgres == [1] * len(files)
    clickhouse = topology.ch(
        "SELECT version, count() AS n FROM orrery_schema_migrations FINAL GROUP BY version "
        "ORDER BY version FORMAT JSONEachRow"
    )
    assert [row["n"] for row in clickhouse] == [1] * len(
        sorted(MIGRATIONS.glob("orrery-storage/migrations/*.sql"))
    )
    for process in processes:
        response = topology.http.get(process.url + "/api/v1/projects", headers={"x-api-key": key})
        assert response.status_code == 200
        assert [item["name"] for item in response.json()["items"]] == ["default"]
    # The same start repeated finds everything in place and changes nothing.
    before = counts()
    for process in processes:
        topology.stop(process, signal.SIGTERM)
    restarted = [topology.spawn("all", migrate=True, env=env, wait=False) for _ in range(2)]
    for process in restarted:
        topology.wait_ready(process)
    assert counts() == before


def test_ops014_kill_9_loses_nothing_acknowledged(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    tenant = topology.tenant("kill")
    ingest = topology.spawn("ingest")
    ledger = Ledger()
    stop = threading.Event()
    project = "kill-" + uid()
    writers = [
        threading.Thread(
            target=storm,
            args=(ingest, tenant, ledger, stop),
            kwargs={"size": 1, "project": project},
        )
        for _ in range(4)
    ]
    feedback: list[tuple[str, str]] = []
    for writer in writers:
        writer.start()
    deadline = time.monotonic() + 30
    while not len(ledger.acknowledged) >= 200:
        assert time.monotonic() < deadline, "the storm never reached 200 acknowledgements"
        time.sleep(0.01)
    # Feedback rides in the same multipart path as the SDK's batches.
    with httpx.Client(timeout=30, trust_env=False) as http:
        for batch in ledger.acknowledged[:5]:
            run = batch[0]
            identifier = uid()
            body = {"id": identifier, "run_id": run["id"], "trace_id": run["id"], "key": "kill"}
            response = http.post(
                ingest.url + "/langsmith/runs/multipart",
                headers=headers(tenant),
                files=[(f"feedback.{identifier}", (None, json.dumps(body), "application/json"))],
            )
            assert response.status_code == 202
            feedback.append((identifier, run["id"]))
    assert topology.stop(ingest, signal.SIGKILL) == -signal.SIGKILL
    time.sleep(0.2)
    stop.set()
    for writer in writers:
        writer.join(timeout=40)
    ingest = topology.restart(ingest)
    assert_durable(topology, ingest, tenant, ledger)
    archived = b"\n".join(body for _, body in topology.archive_bodies())
    with httpx.Client(timeout=30, trust_env=False) as http:
        for identifier, run_id in feedback:
            read = http.get(f"{api.url}/api/v1/feedback/{identifier}", headers=headers(tenant))
            assert read.status_code == 200, ("acknowledged feedback lost", identifier)
            assert read.json()["run_id"] == run_id
            assert identifier.encode() in archived


def test_ops014_a_deferred_update_lost_to_kill_9_comes_back_by_replay(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    tenant = topology.tenant("deferred")
    ingest = topology.spawn("ingest")
    run = run_body()
    with httpx.Client(timeout=30, trust_env=False) as http:
        # No create has been seen: the update is archived and waits in memory.
        update = {
            "id": run["id"],
            "trace_id": run["trace_id"],
            "dotted_order": run["dotted_order"],
            "outputs": {"kept": "by the archive"},
        }
        patched = http.post(
            ingest.url + "/langsmith/runs/batch", json={"patch": [update]}, headers=headers(tenant)
        )
        assert patched.status_code == 202
        topology.wait_archived(run["id"])
        assert topology.stop(ingest, signal.SIGKILL) == -signal.SIGKILL
        ingest = topology.restart(ingest)
        created = http.post(ingest.url + "/langsmith/runs", json=run, headers=headers(tenant))
        assert created.status_code == 202
        lost = read_run(api, tenant, http, run["id"])
        assert lost.status_code == 200
        assert lost.json().get("outputs") is None, "the waiting update died with its process"
        target = "orrery_it_" + uid().replace("-", "")
        replay = subprocess.run(
            [
                str(topology.binary),
                "--clickhouse-database",
                target,
                "replay",
                "--workspace",
                tenant.ids["workspace_id"],
            ],
            env=topology.env,
            cwd=ROOT,
            capture_output=True,
            check=False,
            timeout=120,
        )
        try:
            assert replay.returncode == 0, replay.stderr[-400:]
            rebuilt = topology.spawn("api", env={"ORRERY_CLICKHOUSE_DATABASE": target})
            read = read_run(rebuilt, tenant, http, run["id"])
            assert read.status_code == 200
            assert value(read.json()["outputs"]) == {"kept": "by the archive"}
            assert value(read.json()["inputs"]) == run["inputs"]
            topology.stop(rebuilt, signal.SIGTERM)
        finally:
            topology.ch(f"DROP DATABASE IF EXISTS {target}")


def test_ops013_sigterm_during_a_storm_keeps_acknowledged_and_whole_requests(
    topology: Topology,
) -> None:
    topology.spawn("api", migrate=True)
    tenant = topology.tenant("sigterm")
    ingest = topology.spawn("ingest")
    ledger = Ledger()
    stop = threading.Event()
    project = "sigterm-" + uid()
    writers = [
        threading.Thread(
            target=storm,
            args=(ingest, tenant, ledger, stop),
            kwargs={"size": 8, "project": project},
        )
        for _ in range(8)
    ]
    started = time.monotonic()
    for writer in writers:
        writer.start()
    while len(ledger.acknowledged) < 300:
        assert time.monotonic() - started < 40, "the storm never reached 300 acknowledgements"
        time.sleep(0.01)
    assert topology.stop(ingest, signal.SIGTERM) == 0
    stop.set()
    for writer in writers:
        writer.join(timeout=40)
    assert set(ledger.statuses) <= {202, 503}, ledger.statuses
    ingest = topology.restart(ingest)
    assert_durable(topology, ingest, tenant, ledger)


def normalized(body: dict[str, Any]) -> dict[str, Any]:
    fields = (
        "id",
        "trace_id",
        "name",
        "run_type",
        "status",
        "start_time",
        "end_time",
        "dotted_order",
        "tags",
        "event_count",
    )
    result = {field: body.get(field) for field in fields}
    result.update({f: value(body.get(f)) for f in ("inputs", "outputs")})
    return result


def feed(
    creators: list[Process], updaters: list[Process], tenant: Tenant, runs: list[dict[str, Any]]
) -> None:
    with httpx.Client(timeout=30, trust_env=False) as http:
        for index, run in enumerate(runs):
            creator = creators[index % len(creators)]
            updater = updaters[index % len(updaters)]
            created = http.post(creator.url + "/langsmith/runs", json=run, headers=headers(tenant))
            assert created.status_code == 202
            update = {"outputs": {"n": index}, "end_time": run["start_time"]}
            patched = http.patch(
                f"{updater.url}/langsmith/runs/{run['id']}", json=update, headers=headers(tenant)
            )
            assert patched.status_code == 202


def test_cfg017_two_ingest_processes_give_the_results_of_one(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    one, two = topology.tenant("one"), topology.tenant("two")
    first, second = topology.spawn("ingest"), topology.spawn("ingest")
    runs = [run_body() for _ in range(40)]
    feed([first], [first], one, runs)
    # Each run is created through one process and updated through the other.
    feed([first, second], [second, first], two, runs)
    with httpx.Client(timeout=30, trust_env=False) as http:
        for run in runs:
            alone = read_run(api, one, http, run["id"])
            pair = read_run(api, two, http, run["id"])
            assert alone.status_code == pair.status_code == 200
            assert normalized(alone.json()) == normalized(pair.json())
            assert value(pair.json()["outputs"]) == value(alone.json()["outputs"])


@pytest.mark.parametrize("role", ["api", "ingest", "worker"])
def test_cfg017_killing_any_role_loses_nothing_acknowledged(topology: Topology, role: str) -> None:
    api = topology.spawn("api", migrate=True)
    tenant = topology.tenant("restart-" + role)
    ingest = topology.spawn("ingest")
    worker = topology.spawn("worker")
    runs = [run_body() for _ in range(20)]
    feed([ingest], [ingest], tenant, runs)
    victim = {"api": api, "ingest": ingest, "worker": worker}[role]
    assert topology.stop(victim, signal.SIGKILL) == -signal.SIGKILL
    fresh = topology.restart(victim)
    api, ingest = (fresh if role == "api" else api), (fresh if role == "ingest" else ingest)
    later = run_body()
    feed([ingest], [ingest], tenant, [later])
    with httpx.Client(timeout=30, trust_env=False) as http:
        for index, run in enumerate([*runs, later]):
            read = read_run(api, tenant, http, run["id"])
            assert read.status_code == 200, (role, run["id"])
            assert value(read.json()["inputs"]) == run["inputs"]
            assert value(read.json()["outputs"]) == {"n": index if index < 20 else 0}


@pytest.mark.parametrize("role", ["all", "api", "ingest", "worker"])
def test_cfg002_fam005_grpc_worker_api_and_proxy_follow_the_role(
    topology: Topology, role: str
) -> None:
    topology.spawn("api", migrate=True)
    tenant = topology.tenant("surface-" + role)
    token = topology.admin("create-worker-token", "--name", "surface-" + role)["token"]
    process = topology.spawn(role)
    served = role in ("all", "api")
    with httpx.Client(timeout=10, trust_env=False) as http:
        lease = http.post(
            process.url + "/api/v1/worker/jobs/lease",
            json={"worker_id": "surface", "kinds": ["credential_check"], "wait_seconds": 0},
            headers={"x-api-key": token},
        )
        proxy = http.post(
            process.url + "/api/v1/worker/llm/chat/completions",
            json={"messages": [{"role": "user", "content": "x"}]},
            headers={"x-api-key": token},
        )
    assert lease.status_code == (200 if served else 501)
    assert proxy.status_code == (401 if served else 501)
    if not served:
        for answer in (lease, proxy):
            assert answer.json()["error"]["code"] == "not_implemented"
    with grpc.insecure_channel(f"127.0.0.1:{process.grpc}") as channel:
        export = channel.unary_unary(EXPORT)
        metadata = [("x-api-key", tenant.keys["valid"])]
        if role in ("all", "ingest"):
            assert export(b"", metadata=metadata, timeout=10) == b""
        else:
            with pytest.raises(grpc.RpcError) as error:
                export(b"", metadata=metadata, timeout=10)
            assert error.value.code() == grpc.StatusCode.UNAVAILABLE


def expired_job(topology: Topology, api: Process, tenant: Tenant) -> str:
    """A leased job whose lease ended: only a background reaper can requeue it."""
    identifier = uid()
    workspace = tenant.ids["workspace_id"]
    topology.sql(
        "INSERT INTO job_groups (fairness_key,workspace_id) VALUES "
        f"('{workspace}','{workspace}') ON CONFLICT DO NOTHING"
    )
    topology.sql(
        "INSERT INTO jobs (id,workspace_id,kind,idempotency_key,payload,fairness_key) VALUES "
        f"('{identifier}','{workspace}','security_expired','{identifier}','{{}}','{workspace}')"
    )
    token = topology.admin("create-worker-token", "--name", "reaper")["token"]
    leased = topology.http.post(
        api.url + "/api/v1/worker/jobs/lease",
        json={"worker_id": "gone", "kinds": ["security_expired"], "wait_seconds": 0},
        headers={"x-api-key": token},
    )
    assert leased.status_code == 200
    assert [job["id"] for job in leased.json()["jobs"]] == [identifier]
    topology.sql(f"UPDATE jobs SET locked_until=now()-interval '1 minute' WHERE id='{identifier}'")
    return identifier


def test_fam005_background_loops_run_only_in_worker_and_all(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("loops")
    job = expired_job(topology, api, tenant)
    # The reaper runs every 5 s: three periods without one must change nothing.
    time.sleep(16)
    assert topology.sql(f"SELECT status FROM jobs WHERE id='{job}'") == "leased"
    assert api.popen.poll() is None
    assert ingest.popen.poll() is None
    topology.spawn("worker")
    deadline = time.monotonic() + 20
    while topology.sql(f"SELECT status FROM jobs WHERE id='{job}'") != "queued":
        assert time.monotonic() < deadline, "the worker role did not run the reaper"
        time.sleep(0.2)


@pytest.mark.parametrize("role", ["all", "worker", "api", "ingest"])
def test_fam005_only_the_all_role_supervises_a_worker(topology: Topology, role: str) -> None:
    topology.spawn("api", migrate=True)
    marker = topology.directory / ("supervised-" + role)
    env = {"ORRERY_WORKER_COMMAND": f"touch {marker}; exec sleep 60"}
    if role == "all":
        process = topology.spawn(role, env=env)
        deadline = time.monotonic() + 10
        while not marker.exists():
            assert time.monotonic() < deadline, "the all role did not start its worker"
            time.sleep(0.05)
        assert topology.stop(process, signal.SIGTERM) == 0
        return
    # A split role does not ignore the setting: it refuses to start.
    process = topology.spawn(role, env=env, wait=False)
    assert process.popen.wait(timeout=30) != 0
    assert "only used in the all role" in process.log.read_text()
    assert not marker.exists()


@pytest.mark.parametrize(
    ("role", "path"),
    [
        ("ingest", "/langsmith/runs/batch"),
        ("ingest", "/v1/traces"),
        ("api", "/api/v1/runs/query"),
        ("api", "/api/v1/projects"),
    ],
)
def test_a_refusal_before_a_late_body_is_announced_on_each_role(
    topology: Topology, role: str, path: str
) -> None:
    process = topology.spawn("api", migrate=True)
    if role != "api":
        process = topology.spawn(role)
    body = b'{"name": "late"}'
    head = request_head(
        process.port,
        "POST",
        path,
        [
            ("x-api-key", "not-a-key"),
            ("content-type", "application/json"),
            ("content-length", str(len(body))),
        ],
        close=False,
    )
    outcomes = {two_writes(process.port, head, body)[1] for _ in range(20)}
    assert outcomes <= {"announced", "reused"}, outcomes
