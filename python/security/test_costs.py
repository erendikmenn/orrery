"""Stored costs against later price changes: CST-003/011, CO-08/11, RP-04.

Prices reach an ingest process through its 30-second poll, so a price added
through the API process proves the cross-process path as well.
"""

from __future__ import annotations

import json
import signal
import subprocess
import time
from collections.abc import Iterator
from decimal import Decimal
from typing import Any

import httpx
import pytest

from security.stack import Stack, Tenant, uid
from security.test_limit_payloads import otlp
from security.test_limits import run_body
from security.topology import Process, Topology, headers

USAGE = {
    "input_tokens": 1000,
    "output_tokens": 500,
    "total_tokens": 1500,
    "input_token_details": {"cache_read": 7},
    "output_token_details": {"reasoning": 3},
}
POLL_SECONDS = 31


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Topology(port_offset=200)
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


def priced_run(model: str) -> dict[str, Any]:
    run = run_body()
    run.update(
        {
            "run_type": "llm",
            "end_time": run["start_time"],
            "outputs": {"answer": "ok", "usage_metadata": USAGE},
            "extra": {"metadata": {"ls_model_name": model, "ls_provider": "openai"}},
        }
    )
    return run


def costs(http: httpx.Client, api: Process, tenant: Tenant, run_id: str) -> dict[str, Any]:
    native = http.get(f"{api.url}/api/v1/runs/{run_id}", headers=headers(tenant))
    assert native.status_code == 200
    body = native.json()
    return {field: body.get(field) for field in ("prompt_cost", "completion_cost", "total_cost")}


def compat_costs(
    http: httpx.Client, ingest: Process, tenant: Tenant, run_id: str
) -> dict[str, Any]:
    """The LangSmith read, which belongs to the ingest role."""
    read = http.get(f"{ingest.url}/langsmith/runs/{run_id}", headers=headers(tenant))
    assert read.status_code == 200
    body = read.json()
    return {field: body.get(field) for field in ("prompt_cost", "completion_cost", "total_cost")}


def send(http: httpx.Client, ingest: Process, tenant: Tenant, run: dict[str, Any]) -> None:
    response = http.post(ingest.url + "/langsmith/runs", json=run, headers=headers(tenant))
    assert response.status_code == 202


def wait_for_price(
    http: httpx.Client, api: Process, ingest: Process, tenant: Tenant, model: str, total: str
) -> str:
    """Runs of ``model`` until one is priced at ``total``; the poll bounds the wait."""
    deadline = time.monotonic() + POLL_SECONDS
    while True:
        run = priced_run(model)
        send(http, ingest, tenant, run)
        stored = costs(http, api, tenant, run["id"])["total_cost"]
        if stored is not None and Decimal(str(stored)) == Decimal(total):
            return str(run["id"])
        assert time.monotonic() < deadline, f"price {total} not used within the poll: {stored}"
        time.sleep(0.5)


def price(api: Process, tenant: Tenant, http: httpx.Client, model: str, factor: int) -> None:
    created = http.post(
        api.url + "/api/v1/model-prices",
        json={
            "model_pattern": f"^{model}$",
            "input_usd_per_million": factor,
            "output_usd_per_million": 2 * factor,
        },
        headers=headers(tenant),
    )
    assert created.status_code == 201, created.text[:200]


def event_rows(
    topology: Topology, run_id: str, database: str | None = None
) -> list[dict[str, Any]]:
    source = f"{database}.run_events" if database else "run_events"
    return topology.ch(
        f"SELECT * FROM {source} WHERE run_id='{run_id}' ORDER BY event_id FORMAT JSONEachRow"
    )


def test_cst011_co08_rp04_a_new_price_rewrites_nothing_and_replay_prices_as_of_receipt(
    topology: Topology,
) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("prices")
    model = "cst011-" + uid()
    with httpx.Client(timeout=30, trust_env=False) as http:
        price(api, tenant, http, model, 1)
        # 1,000 input and 500 output tokens at 1 and 2 USD per million.
        old_run = wait_for_price(http, api, ingest, tenant, model, "0.002")
        stored = costs(http, api, tenant, old_run)
        compat_stored = compat_costs(http, ingest, tenant, old_run)
        assert Decimal(str(compat_stored["total_cost"])) == Decimal("0.002")
        rows = event_rows(topology, old_run)
        price(api, tenant, http, model, 10)
        new_run = wait_for_price(http, api, ingest, tenant, model, "0.02")
        assert costs(http, api, tenant, old_run) == stored
        assert event_rows(topology, old_run) == rows
        assert compat_costs(http, ingest, tenant, old_run) == compat_stored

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
            cwd=topology.binary.parents[2],
            capture_output=True,
            check=False,
            timeout=120,
        )
        try:
            assert replay.returncode == 0, replay.stderr[-400:]
            rebuilt = topology.spawn("api", env={"ORRERY_CLICKHOUSE_DATABASE": target})
            assert costs(http, rebuilt, tenant, old_run) == stored
            total = costs(http, rebuilt, tenant, new_run)["total_cost"]
            assert Decimal(str(total)) == Decimal("0.02")
            topology.stop(rebuilt, signal.SIGTERM)
        finally:
            topology.ch(f"DROP DATABASE IF EXISTS {target}")


def models(completion: str) -> str:
    return json.dumps(
        {
            "data": [
                {"id": "acme/same", "pricing": {"prompt": "0.000001", "completion": "0.000002"}},
                {"id": "acme/moved", "pricing": {"prompt": "0.000001", "completion": completion}},
            ]
        }
    )


def test_co11_sync_prices_adds_one_row_and_later_events_use_it(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("sync")
    saved = topology.directory / "models.json"
    saved.write_text(models("0.000002"))
    assert topology.admin("sync-prices", "--from-file", str(saved))["added"] == 2
    with httpx.Client(timeout=30, trust_env=False) as http:
        old_run = wait_for_price(http, api, ingest, tenant, "acme/moved", "0.002")
        stored = costs(http, api, tenant, old_run)
        saved.write_text(models("0.000008"))
        changed = topology.admin("sync-prices", "--from-file", str(saved))
        assert changed["added"] == 1
        wait_for_price(http, api, ingest, tenant, "acme/moved", "0.005")
        same = priced_run("acme/same")
        send(http, ingest, tenant, same)
        assert Decimal(str(costs(http, api, tenant, same["id"])["total_cost"])) == Decimal("0.002")
        assert costs(http, api, tenant, old_run) == stored


def usage_attributes(usage: dict[str, Any]) -> list[dict[str, Any]]:
    values = {
        "gen_ai.operation.name": {"stringValue": "chat"},
        "gen_ai.usage.input_tokens": {"intValue": str(usage["input_tokens"])},
        "gen_ai.usage.output_tokens": {"intValue": str(usage["output_tokens"])},
        "gen_ai.usage.total_tokens": {"intValue": str(usage["total_tokens"])},
        "gen_ai.usage.cache_read.input_tokens": {"intValue": "7"},
        "gen_ai.usage.reasoning.output_tokens": {"intValue": "3"},
    }
    return [{"key": key, "value": value} for key, value in values.items()]


def otlp_run(stack: Stack, tenant: Tenant, attributes: list[dict[str, Any]]) -> str:
    body = otlp({})
    span = body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
    span["name"] = marker = uid()
    span["attributes"] = attributes
    response = stack.request(tenant, "POST", "/v1/traces", body=body)
    assert response.status_code == 200
    [row] = stack.ch(f"SELECT run_id FROM run_events WHERE name='{marker}' FORMAT JSONEachRow")
    return str(row["run_id"])


def token_view(stack: Stack, tenant: Tenant, run_id: str) -> dict[str, Any]:
    native = stack.request(tenant, "GET", f"/api/v1/runs/{run_id}")
    compat = stack.request(tenant, "GET", f"/langsmith/runs/{run_id}")
    assert native.status_code == compat.status_code == 200
    a, b = native.json(), compat.json()
    return {
        "usage_details": a.get("usage_details"),
        "native": [a.get(f) for f in ("prompt_tokens", "completion_tokens", "total_tokens")],
        "compat": [b.get(f) for f in ("prompt_tokens", "completion_tokens", "total_tokens")],
        "details": [b.get("prompt_token_details"), b.get("completion_token_details")],
    }


def test_cst003_both_protocols_read_back_the_same_usage(stack: Stack) -> None:
    tenant = stack.tenants[0]
    run = priced_run("usage-" + uid())
    assert stack.request(tenant, "POST", "/langsmith/runs", body=run).status_code == 202
    over_langsmith = token_view(stack, tenant, run["id"])
    over_otlp = token_view(stack, tenant, otlp_run(stack, tenant, usage_attributes(USAGE)))
    assert over_langsmith["native"] == [1000, 500, 1500]
    assert over_langsmith["usage_details"] == USAGE
    assert over_otlp == over_langsmith


def test_cst003_invalid_token_counts_are_dropped_by_both_protocols(stack: Stack) -> None:
    tenant = stack.tenants[0]
    bad = {"input_tokens": -5, "output_tokens": "many", "total_tokens": -1}
    run = priced_run("usage-" + uid())
    run["outputs"]["usage_metadata"] = bad
    assert stack.request(tenant, "POST", "/langsmith/runs", body=run).status_code == 202
    over_langsmith = token_view(stack, tenant, run["id"])
    attributes = [
        {"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
        {"key": "gen_ai.usage.input_tokens", "value": {"intValue": "-5"}},
        {"key": "gen_ai.usage.output_tokens", "value": {"stringValue": "many"}},
        {"key": "gen_ai.usage.total_tokens", "value": {"intValue": "-1"}},
    ]
    over_otlp = token_view(stack, tenant, otlp_run(stack, tenant, attributes))
    assert over_langsmith["native"] == over_otlp["native"] == [None, None, None]
    assert over_langsmith["compat"] == over_otlp["compat"] == [None, None, None]
