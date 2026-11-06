"""MRG-019 and MRG-040: stored events against the independent merge model.

The reference is `orrery_oracle`, which never reads a product row. Its server
assigned inputs (request id, receive time, seq) come from the raw archive, and
the rest from what the test sent, so a wrong merge cannot agree by construction.
"""

from __future__ import annotations

import datetime as dt
import json
import random
import subprocess
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any
from uuid import UUID

import pytest

from orrery_e2e.acceptance import Server
from orrery_oracle.merge import merge
from orrery_oracle.model.events import Envelope, Identity, event_kind, make_event, timestamp_us
from security.stack import Stack, Tenant, timestamp, uid
from security.test_limits import run_body
from security.topology import Topology, headers

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Topology(port_offset=300)
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


def test_mrg019_replayed_and_retried_events_keep_one_content_per_key(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("keys")
    run = run_body()
    update = {
        "id": run["id"],
        "trace_id": run["trace_id"],
        "dotted_order": run["dotted_order"],
        "outputs": {"answer": 1},
        "end_time": timestamp(),
    }
    body = {"post": [run], "patch": [update]}
    for _ in range(3):  # An SDK retry repeats the same bytes as a new request.
        answer = topology.http.post(
            ingest.url + "/langsmith/runs/batch", json=body, headers=headers(tenant)
        )
        assert answer.status_code == 202
    topology.wait_archived(run["id"])
    assert topology.merge_key_conflicts() == []

    # Replaying into the same tables stores every key a second time.
    replay = subprocess.run(
        [
            str(topology.binary),
            "replay",
            "--workspace",
            tenant.ids["workspace_id"],
            "--allow-existing",
        ],
        env=topology.env,
        cwd=ROOT,
        capture_output=True,
        check=False,
        timeout=120,
    )
    assert replay.returncode == 0, replay.stderr[-400:]
    [row] = topology.ch(
        "SELECT count() AS rows, uniqExact(event_id) AS keys FROM run_events "
        f"WHERE run_id='{run['id']}' FORMAT JSONEachRow"
    )
    assert int(row["rows"]) == 2 * int(row["keys"]) > 0
    assert topology.merge_key_conflicts() == []
    read = topology.http.get(f"{api.url}/api/v1/runs/{run['id']}", headers=headers(tenant))
    assert read.json()["outputs"]["value"] == {"answer": 1}


def test_mrg019_the_invariant_query_reports_two_contents_under_one_key(topology: Topology) -> None:
    topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("forged")
    run = run_body()
    answer = topology.http.post(ingest.url + "/langsmith/runs", json=run, headers=headers(tenant))
    assert answer.status_code == 202
    assert topology.merge_key_conflicts() == []
    topology.ch(
        "INSERT INTO run_events SELECT * REPLACE ('forged' AS name) FROM run_events "
        f"WHERE run_id='{run['id']}'"
    )
    conflicts = topology.merge_key_conflicts()
    assert [row["run_id"] for row in conflicts] == [run["id"]]


def wire_time(microseconds: int) -> str:
    moment = dt.datetime.fromtimestamp(microseconds / 1_000_000, dt.UTC)
    return moment.isoformat().replace("+00:00", "Z")


def script(rng: random.Random, run: dict[str, Any]) -> list[dict[str, Any]]:
    """One create and some updates of ``run``: the operations a producer could send."""
    start = timestamp_us(run["start_time"])
    operations: list[dict[str, Any]] = [{"kind": "post", "body": run}]
    for index in range(rng.randint(1, 5)):
        update: dict[str, Any] = {
            "id": run["id"],
            "trace_id": run["trace_id"],
            "dotted_order": run["dotted_order"],
            "marker": uid(),
        }
        choice = rng.choice(["outputs", "tags", "name", "extra"])
        if choice == "outputs":
            update["outputs"] = {"step": index}
        elif choice == "tags":
            update["tags"] = [f"tag-{index}"]
        elif choice == "name":
            update["name"] = f"renamed-{index}"
        else:
            update["extra"] = {"metadata": {"step": index}}
        if rng.random() < 0.6:
            # Before the start, within it, or two hours ahead of the clock.
            skew = rng.choice([-30, 0, 1, 2, 7200])
            update["end_time"] = wire_time(start + skew * 1_000_000 + index)
        operations.append({"kind": "patch", "body": update})
    return operations


def delivered(rng: random.Random, operations: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Any order, with some requests retried as a new request."""
    order = list(operations)
    rng.shuffle(order)
    return order + [dict(op) for op in rng.sample(operations, rng.randint(0, 2))]


def archived_envelopes(topology: Stack, workspace: str) -> dict[str, tuple[dict[str, Any], Any]]:
    records: dict[str, tuple[dict[str, Any], Any]] = {}
    for envelope, body in archive_records(topology):
        if envelope["workspace_id"] == workspace and envelope["protocol"] == "langsmith-batch":
            records[envelope["request_id"]] = (envelope, json.loads(body))
    return records


def archive_records(stack: Stack) -> list[tuple[dict[str, Any], bytes]]:
    return Server("", stack.blobs, stack.blobs).archive()


NORMALIZED = ("name", "tags", "outputs", "end_time", "extra")


def values_of(body: dict[str, Any]) -> dict[str, Any]:
    values: dict[str, Any] = {}
    for field in NORMALIZED:
        if field in body and body[field] is not None:
            values[field] = timestamp_us(body[field]) if field == "end_time" else body[field]
    return values


def expected_state(
    run: dict[str, Any], project: UUID, tenant: Tenant, requests: dict[str, Any]
) -> Any:
    workspace = UUID(tenant.ids["workspace_id"])
    identity = Identity(
        workspace, project, UUID(run["trace_id"]), UUID(run["id"]), timestamp_us(run["start_time"])
    )
    events = []
    for envelope, body in requests.values():
        for operation, create in ((body.get("post"), True), (body.get("patch"), False)):
            for item in operation or []:
                if item["id"] != run["id"]:
                    continue
                values = values_of(item)
                frame = Envelope(
                    UUID(envelope["request_id"]),
                    timestamp_us(envelope["received_at"]),
                    workspace,
                    envelope["seq_base"],
                    envelope["seq_count"],
                )
                kind = event_kind("langsmith", create=create, has_end="end_time" in values)
                events.append(make_event(identity, frame, 0, kind, "langsmith", values))
    return merge(events)


def differences(
    stack: Stack, tenant: Tenant, run: dict[str, Any], requests: dict[str, Any]
) -> list[tuple[str, Any, Any, Any]]:
    """The fields where a read through either API differs from the reference merge."""
    native = stack.request(tenant, "GET", f"/api/v1/runs/{run['id']}").json()
    compat = stack.request(tenant, "GET", f"/langsmith/runs/{run['id']}").json()
    values = expected_state(run, UUID(native["project_id"]), tenant, requests).values
    outputs = native.get("outputs")
    end = native.get("end_time")
    end_us = timestamp_us(end) if end else None
    reads = [
        ("name", native["name"], compat["name"], values["name"]),
        ("tags", native["tags"], compat["tags"], values["tags"]),
        (
            "outputs",
            outputs["value"] if outputs else None,
            compat.get("outputs"),
            values.get("outputs"),
        ),
        ("end_time", end_us, end_us, values.get("end_time")),
    ]
    return [read for read in reads if not read[1] == read[2] == read[3]]


@pytest.mark.parametrize("seed", range(10))
def test_mrg040_random_interleavings_read_back_like_the_reference_merge(
    stack: Stack, seed: int
) -> None:
    rng = random.Random(seed)
    tenant = stack.tenants[2]
    runs = [run_body() for _ in range(3)]
    for run in runs:
        run["name"] = "original"
        run["tags"] = ["start"]
    scripts = [delivered(rng, script(rng, run)) for run in runs]
    pending = [op for ops in scripts for op in ops]
    rng.shuffle(pending)
    for op in pending:
        body = {op["kind"]: [op["body"]]}
        answer = stack.request(tenant, "POST", "/langsmith/runs/batch", body=body)
        assert answer.status_code == 202
    deadline = time.monotonic() + 10
    for run in runs:
        while stack.request(tenant, "GET", f"/api/v1/runs/{run['id']}").status_code != 200:
            assert time.monotonic() < deadline
            time.sleep(0.05)
    # Deferred updates of a late create re-resolve on a timer, then wait for a write
    # group: a run read now can lag the model, so read until it agrees or time runs out.
    requests = archived_envelopes(stack, tenant.ids["workspace_id"])
    deadline = time.monotonic() + 10
    for run in runs:
        while differing := differences(stack, tenant, run, requests):
            assert time.monotonic() < deadline, differing
            time.sleep(0.05)


def test_ls21_a_skewed_producer_time_is_clamped_to_five_minutes_past_receipt(stack: Stack) -> None:
    tenant = stack.tenants[2]
    run = run_body()
    assert stack.request(tenant, "POST", "/langsmith/runs", body=run).status_code == 202
    ahead = dt.datetime.now(dt.UTC) + dt.timedelta(hours=2)
    update = {
        "id": run["id"],
        "trace_id": run["trace_id"],
        "dotted_order": run["dotted_order"],
        "outputs": {"from": "skewed clock"},
        "end_time": ahead.isoformat().replace("+00:00", "Z"),
    }
    answer = stack.request(tenant, "POST", "/langsmith/runs/batch", body={"patch": [update]})
    assert answer.status_code == 202
    [row] = stack.ch(
        "SELECT toUnixTimestamp64Micro(event_time) AS event_us, "
        "toUnixTimestamp64Micro(received_at) AS received_us FROM run_events "
        f"WHERE run_id='{run['id']}' AND kind='end' FORMAT JSONEachRow"
    )
    assert int(row["event_us"]) == int(row["received_us"]) + 300_000_000
    read = stack.request(tenant, "GET", f"/api/v1/runs/{run['id']}").json()
    assert read["outputs"]["value"] == {"from": "skewed clock"}
