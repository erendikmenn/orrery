"""LIM-037/038/043/044 command boundaries and persistent outcomes."""

from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime, timedelta

import pytest

from security.stack import Stack, uid
from security.test_limit_fields import body_for


def test_lim037_workspace_price_rows_serial_and_concurrent(stack: Stack) -> None:
    tenant = stack.tenants[3]
    path = "/api/v1/model-prices"
    # This tenant starts without prices. Fill to 499 in its own workspace.
    for _ in range(499):
        assert (
            stack.request(tenant, "POST", path, body=body_for(stack, "model-prices")).status_code
            == 201
        )
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(
            pool.map(
                lambda _: (
                    stack.request(
                        tenant, "POST", path, body=body_for(stack, "model-prices")
                    ).status_code
                ),
                range(2),
            )
        )
    assert sorted(results) == [201, 409]
    before = stack.snapshot()
    assert (
        stack.request(tenant, "POST", path, body=body_for(stack, "model-prices")).status_code == 409
    )
    assert before == stack.snapshot()
    rows = stack.sql(
        "SELECT count(*) AS n FROM model_prices "
        f"WHERE workspace_id = '{tenant.ids['workspace_id']}'"
    )
    assert int(rows) == 500


@pytest.mark.parametrize("maximum", [1, 4096, 4097, 0])
def test_lim038_credential_test_token_boundary(stack: Stack, maximum: int) -> None:
    tenant = stack.tenants[0]
    before = stack.snapshot()
    response = stack.request(
        tenant,
        "POST",
        f"/api/v1/provider-credentials/{tenant.ids['credential_id']}/test",
        body={"model": "fixture", "through_worker": True, "max_tokens": maximum},
    )
    if maximum in (0, 4097):
        assert before == stack.snapshot()
        assert response.status_code == 400
    else:
        assert response.status_code == 202
        job = response.json()["id"]
        assert stack.request(tenant, "GET", f"/api/v1/jobs/{job}").status_code == 200
        assert stack.request(tenant, "POST", f"/api/v1/jobs/{job}/cancel").status_code == 200


@pytest.mark.parametrize("case", ["at", "over", "future"])
def test_lim043_backfill_range_exactly_400_days(stack: Stack, case: str) -> None:
    tenant = stack.tenants[0]
    rule = stack.create(tenant, "/api/v1/evaluator-rules", body_for(stack, "evaluator-rules"))
    end = datetime.now(UTC) - timedelta(seconds=5)
    start = end - timedelta(days=400, microseconds=case == "over")
    if case == "future":
        end = datetime.now(UTC) + timedelta(days=1)
        start = end - timedelta(hours=1)
    before = stack.snapshot()
    response = stack.request(
        tenant,
        "POST",
        f"/api/v1/evaluator-rules/{rule['id']}/backfill",
        body={"start_time": start.isoformat(), "end_time": end.isoformat()},
    )
    if case == "at":
        assert response.status_code == 202
        assert response.json()["backfill"]["status"] == "running"
    else:
        assert before == stack.snapshot()
        assert response.status_code == 400


@pytest.mark.parametrize("count", [0, 1, 1000, 1001])
def test_lim044_annotation_item_count(stack: Stack, count: int) -> None:
    tenant = stack.tenants[0]
    queue = stack.create(tenant, "/api/v1/annotation-queues", {"name": uid()})
    before = stack.snapshot()
    response = stack.http.post(
        stack.endpoint + f"/api/v1/annotation-queues/{queue['id']}/items",
        json={"run_ids": [tenant.ids["run_id"]] * count},
        headers={"x-api-key": tenant.keys["valid"]},
        timeout=300,
    )
    if count in (0, 1001):
        assert before == stack.snapshot()
        assert response.status_code == 400
    else:
        assert response.status_code == 201
        read = stack.request(tenant, "GET", f"/api/v1/annotation-queues/{queue['id']}/items")
        assert read.status_code == 200
        assert len(read.json()["items"]) == 1


@pytest.mark.parametrize("wait", [0, 60, 61, -1])
def test_lim044_dry_run_wait(stack: Stack, request: pytest.FixtureRequest, wait: int) -> None:
    if wait == 60 and not request.config.getoption("--security-heavy"):
        pytest.skip("60 second job wait: just security limits")
    tenant = stack.tenants[0]
    before = stack.snapshot()
    response = stack.http.post(
        stack.endpoint + "/api/v1/evaluators/test",
        json={
            "evaluator_id": tenant.ids["evaluator_id"],
            "run_id": tenant.ids["run_id"],
            "wait_seconds": wait,
        },
        headers={"x-api-key": tenant.keys["valid"]},
        timeout=90,
    )
    if wait in (-1, 61):
        assert before == stack.snapshot()
        assert response.status_code == 400
    else:
        assert response.status_code == 202
        job = response.json()["id"]
        assert stack.request(tenant, "POST", f"/api/v1/jobs/{job}/cancel").status_code == 200
