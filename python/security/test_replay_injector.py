"""RP-02/03/05: crafted archive segments replayed by the real binary.

Live ingest cannot choose a receive time or a `seq`. The archive format is a
contract, so these tests write segments by hand and let `orrery replay` read
them: receive times and sequence numbers become exact inputs.
"""

from __future__ import annotations

import datetime as dt
import json
import struct
import subprocess
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
import zstandard

from orrery_oracle.model.ids import event_id
from security.stack import uid
from security.topology import Process, Topology, headers

ROOT = Path(__file__).resolve().parents[2]
BASE = dt.datetime(2026, 11, 1, 12, 0, 0, tzinfo=dt.UTC)


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Topology(port_offset=400)
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


def rfc3339(moment: dt.datetime) -> str:
    return moment.isoformat(timespec="microseconds").replace("+00:00", "Z")


def uuid7(moment: dt.datetime) -> str:
    """A UUIDv7 of this moment, so a crafted request id reads like a real one."""
    milliseconds = int(moment.timestamp() * 1000)
    tail = uuid.uuid4().int & ((1 << 74) - 1)
    value = (
        (milliseconds << 80)
        | (0x7 << 76)
        | ((tail >> 62) << 64)
        | (0b10 << 62)
        | (tail & ((1 << 62) - 1))
    )
    return str(uuid.UUID(int=value))


def record(
    workspace: str,
    received: dt.datetime,
    seq: int,
    body: dict[str, Any],
    *,
    request: str | None = None,
) -> tuple[dict[str, Any], bytes]:
    envelope = {
        "v": 1,
        "request_id": request or uuid7(received),
        "received_at": rfc3339(received),
        "workspace_id": workspace,
        "protocol": "langsmith-batch",
        "path": "/langsmith/runs/batch",
        "content_type": "application/json",
        "seq_base": seq,
        "seq_count": len(body.get("post", [])) + len(body.get("patch", [])),
        "mapping_rules": 1,
    }
    return envelope, json.dumps(body).encode()


def write_segment(
    topology: Topology,
    workspace: str,
    moment: dt.datetime,
    records: list[tuple[dict[str, Any], bytes]],
) -> None:
    raw = b""
    for envelope, body in records:
        encoded = json.dumps(envelope).encode()
        raw += struct.pack(">I", len(encoded)) + encoded + struct.pack(">Q", len(body)) + body
    folder = topology.blobs / "archive/v1" / workspace / moment.strftime("%Y/%m/%d/%H")
    folder.mkdir(parents=True, exist_ok=True)
    name = f"injected-{uuid7(moment)}.seg.zst"
    data = zstandard.ZstdCompressor(write_checksum=True).compress(raw)
    (folder / name).write_bytes(data)


def replay(topology: Topology, workspace: str) -> str:
    target = "orrery_it_" + uid().replace("-", "")
    done = subprocess.run(
        [
            str(topology.binary),
            "--clickhouse-database",
            target,
            "replay",
            "--workspace",
            workspace,
        ],
        env=topology.env,
        cwd=ROOT,
        capture_output=True,
        check=False,
        timeout=120,
    )
    assert done.returncode == 0, done.stderr[-400:]
    return target


def run_operation(identifier: str, start: dt.datetime, project: str | None) -> dict[str, Any]:
    order = start.strftime("%Y%m%dT%H%M%S%fZ") + identifier
    run = {
        "id": identifier,
        "trace_id": identifier,
        "dotted_order": order,
        "name": "injected",
        "run_type": "chain",
        "start_time": rfc3339(start),
        "inputs": {"from": "injector"},
    }
    return {**run, "session_name": project} if project else run


def update_operation(run: dict[str, Any], **fields: Any) -> dict[str, Any]:
    return {
        "id": run["id"],
        "trace_id": run["trace_id"],
        "dotted_order": run["dotted_order"],
        **fields,
    }


def prepared(topology: Topology) -> tuple[Process, str, Any]:
    api = topology.spawn("api", migrate=True)
    tenant = topology.tenant("injector")
    # Replay resolves names against the metadata store; it creates no project.
    for name in ("injected", "named-project"):
        created = topology.http.post(
            api.url + "/langsmith/sessions", json={"name": name}, headers=headers(tenant)
        )
        assert created.status_code == 200
    return api, tenant.ids["workspace_id"], tenant


def test_rp02_equal_seq_is_decided_by_event_id_bytes_in_either_order(topology: Topology) -> None:
    api, workspace, tenant = prepared(topology)
    run = run_operation(uid(), BASE, "injected")
    end = rfc3339(BASE + dt.timedelta(seconds=1))
    first, second = uuid7(BASE), uuid7(BASE)
    winner = max((first, second), key=lambda request: event_id(uuid.UUID(request), 0).bytes)
    outputs = {first: {"from": "first"}, second: {"from": "second"}}
    records = [
        record(workspace, BASE, 100, {"post": [run]}),
        *(
            record(
                workspace,
                BASE + dt.timedelta(seconds=2),
                200,
                {"patch": [update_operation(run, end_time=end, outputs=outputs[request])]},
                request=request,
            )
            for request in (first, second)
        ),
    ]
    results = []
    for ordering in (records, [records[0], records[2], records[1]]):
        for path in topology.blobs.glob("archive/**/injected-*"):
            path.unlink()
        write_segment(topology, workspace, BASE, ordering)
        target = replay(topology, workspace)
        try:
            rebuilt = topology.spawn("api", env={"ORRERY_CLICKHOUSE_DATABASE": target})
            read = topology.http.get(
                f"{rebuilt.url}/api/v1/runs/{run['id']}", headers=headers(tenant)
            )
            assert read.status_code == 200
            results.append(read.json()["outputs"]["value"])
        finally:
            topology.ch(f"DROP DATABASE IF EXISTS {target}")
    assert results == [outputs[winner], outputs[winner]]
    del api


@pytest.mark.parametrize(("offset", "clamped"), [(-1, False), (1, True)])
def test_rp03_producer_time_one_microsecond_around_the_clamp(
    topology: Topology, offset: int, clamped: bool
) -> None:
    _, workspace, _ = prepared(topology)
    run = run_operation(uid(), BASE, "injected")
    ceiling = BASE + dt.timedelta(minutes=5)
    producer = ceiling + dt.timedelta(microseconds=offset)
    write_segment(
        topology,
        workspace,
        BASE,
        [
            record(workspace, BASE, 100, {"post": [run]}),
            record(
                workspace, BASE, 200, {"patch": [update_operation(run, end_time=rfc3339(producer))]}
            ),
        ],
    )
    target = replay(topology, workspace)
    try:
        [row] = topology.ch(
            "SELECT toUnixTimestamp64Micro(event_time) AS event_us, "
            "toUnixTimestamp64Micro(end_time) AS end_us "
            f"FROM {target}.run_events WHERE run_id='{run['id']}' AND kind='end' FORMAT JSONEachRow"
        )
    finally:
        topology.ch(f"DROP DATABASE IF EXISTS {target}")
    expected = ceiling if clamped else producer
    assert int(row["event_us"]) == int(expected.timestamp() * 1_000_000)
    assert int(row["end_us"]) == int(producer.timestamp() * 1_000_000)


@pytest.mark.parametrize(
    ("milliseconds", "joined"),
    [
        (59_900, True),
        pytest.param(
            60_100,
            False,
            marks=pytest.mark.xfail(
                strict=True,
                reason="RP-05 finding, expires 2027-06-01: replay measures the deferral window "
                "in process time, so a create 60.1 s of receive time later still joins",
            ),
        ),
    ],
)
def test_rp05_a_deferred_update_waits_sixty_seconds_of_receive_time(
    topology: Topology, milliseconds: int, joined: bool
) -> None:
    _, workspace, _ = prepared(topology)
    run = run_operation(uid(), BASE, "named-project")
    create_at = BASE + dt.timedelta(milliseconds=milliseconds)
    write_segment(
        topology,
        workspace,
        BASE,
        [
            record(workspace, BASE, 100, {"patch": [update_operation(run, outputs={"early": 1})]}),
            record(workspace, create_at, 200, {"post": [run]}),
        ],
    )
    target = replay(topology, workspace)
    try:
        rows = topology.ch(
            f"SELECT kind, project_id FROM {target}.run_events WHERE run_id='{run['id']}' "
            "FORMAT JSONEachRow"
        )
    finally:
        topology.ch(f"DROP DATABASE IF EXISTS {target}")
    projects = {row["kind"]: row["project_id"] for row in rows}
    assert (projects["update"] == projects["start"]) is joined


def test_ls21_a_clamped_producer_time_lets_a_later_server_timed_update_win(
    topology: Topology,
) -> None:
    api, workspace, tenant = prepared(topology)
    run = run_operation(uid(), BASE, "injected")
    skewed = rfc3339(BASE + dt.timedelta(hours=2))
    later = BASE + dt.timedelta(minutes=6)
    write_segment(
        topology,
        workspace,
        BASE,
        [
            record(workspace, BASE, 100, {"post": [run]}),
            record(
                workspace,
                BASE,
                200,
                {"patch": [update_operation(run, end_time=skewed, outputs={"from": "skewed"})]},
            ),
            record(
                workspace,
                later,
                300,
                {"patch": [update_operation(run, outputs={"from": "server"})]},
            ),
        ],
    )
    target = replay(topology, workspace)
    try:
        rebuilt = topology.spawn("api", env={"ORRERY_CLICKHOUSE_DATABASE": target})
        read = topology.http.get(f"{rebuilt.url}/api/v1/runs/{run['id']}", headers=headers(tenant))
        assert read.status_code == 200
        assert read.json()["outputs"]["value"] == {"from": "server"}
    finally:
        topology.ch(f"DROP DATABASE IF EXISTS {target}")
    del api
