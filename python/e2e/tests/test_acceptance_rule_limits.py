"""LIM-043: rule and backfill boundaries preserve persisted configuration."""

from __future__ import annotations

import datetime as dt
import uuid
from collections.abc import Iterator
from typing import Any

import httpx
import pytest

from orrery_e2e import api

pytestmark = pytest.mark.e2e


@pytest.fixture
def rule_resources(auth_orrery: tuple[str, str, str]) -> Iterator[tuple[str, str, dict[str, Any]]]:
    endpoint, key, _ = auth_orrery
    project = api.post(endpoint, "/projects", {"name": f"limits-{uuid.uuid4().hex}"}, key=key)
    evaluator = api.post(
        endpoint,
        "/evaluators",
        {
            "name": f"limits-{uuid.uuid4().hex}",
            "kind": "code",
            "feedback_keys": ["score"],
            "config": {"source": "def evaluate(run, example):\n    return {'score': 1}\n"},
        },
        key=key,
    )
    body = {
        "name": f"limits-{uuid.uuid4().hex}",
        "evaluator_id": evaluator["id"],
        "enabled": False,
        "target_kind": "project",
        "project_id": project["id"],
        "sampling_rate": 1,
        "grace_seconds": 0,
    }
    rule = api.post(endpoint, "/evaluator-rules", body, key=key)
    try:
        yield endpoint, key, {"body": body, "rule": rule}
    finally:
        api.delete(endpoint, f"/evaluator-rules/{rule['id']}", key=key)
        api.delete(endpoint, f"/evaluators/{evaluator['id']}", key=key)
        api.delete(endpoint, f"/projects/{project['id']}", key=key)


@pytest.mark.parametrize(
    ("field", "accepted", "refused"),
    [
        ("name", "x", ""),
        ("name", "x" * 256, "x" * 257),
        ("sampling_rate", 0.0000001, 0),
        ("sampling_rate", 1, 1.0000001),
        ("sampling_rate", 1, "1"),
        ("grace_seconds", 0, -1),
        ("grace_seconds", 3600, 3601),
    ],
)
def test_acceptance_rule_write_boundaries_leave_refused_replacements_unchanged(
    rule_resources: tuple[str, str, dict[str, Any]], field: str, accepted: Any, refused: Any
) -> None:
    endpoint, key, data = rule_resources
    path = f"/evaluator-rules/{data['rule']['id']}"
    body = {**data["body"], field: accepted}
    valid = api.put(endpoint, path, body, key=key)
    assert valid[field] == accepted
    assert api.get(endpoint, path, key=key) == valid
    with pytest.raises(api.ApiError) as error:
        api.put(endpoint, path, {**body, field: refused}, key=key)
    assert error.value.status == 400
    assert error.value.body["error"]["code"] == "invalid_request"
    assert error.value.body["error"]["message"]
    assert api.get(endpoint, path, key=key) == valid


def test_acceptance_backfill_range_boundary_cannot_replace_a_valid_range(
    rule_resources: tuple[str, str, dict[str, Any]],
) -> None:
    endpoint, key, data = rule_resources
    path = f"/evaluator-rules/{data['rule']['id']}"
    end = dt.datetime.now(dt.UTC) - dt.timedelta(hours=1)
    start = end - dt.timedelta(days=400)
    body = {"start_time": start.isoformat(), "end_time": end.isoformat()}
    valid = api.post(endpoint, path + "/backfill", body, key=key)
    assert dt.datetime.fromisoformat(valid["backfill"]["start_time"]) == start
    assert dt.datetime.fromisoformat(valid["backfill"]["end_time"]) == end
    for refused in [
        {**body, "start_time": (start - dt.timedelta(microseconds=1)).isoformat()},
        {**body, "start_time": end.isoformat()},
        {
            "start_time": end.isoformat(),
            "end_time": (dt.datetime.now(dt.UTC) + dt.timedelta(minutes=2)).isoformat(),
        },
    ]:
        with pytest.raises(api.ApiError) as error:
            api.post(endpoint, path + "/backfill", refused, key=key)
        assert error.value.status == 400
        assert error.value.body["error"]["code"] == "invalid_request"
        after = api.get(endpoint, path, key=key)
        assert after["backfill"]["start_time"] == valid["backfill"]["start_time"]
        assert after["backfill"]["end_time"] == valid["backfill"]["end_time"]
        assert after["backfill"]["jobs_enqueued"] == 0


@pytest.mark.xfail(
    strict=True, reason="B2-RULE-001 / LIM-043: future backfill end accepted and persisted"
)
def test_acceptance_backfill_refuses_a_near_future_end_without_persisting_it(
    rule_resources: tuple[str, str, dict[str, Any]],
) -> None:
    endpoint, key, data = rule_resources
    path = f"/evaluator-rules/{data['rule']['id']}"
    before = api.get(endpoint, path, key=key)
    assert before["backfill"] is None
    now = dt.datetime.now(dt.UTC)
    response = httpx.post(
        endpoint + "/api/v1" + path + "/backfill",
        headers={"x-api-key": key},
        json={
            "start_time": (now - dt.timedelta(hours=1)).isoformat(),
            "end_time": (now + dt.timedelta(seconds=30)).isoformat(),
        },
    )
    after = api.get(endpoint, path, key=key)
    if response.status_code == 202:
        assert after["backfill"]["end_time"] == response.json()["backfill"]["end_time"]
    assert response.status_code == 400, "B2-RULE-001 / LIM-043: future end accepted and persisted"
    assert response.json()["error"]["code"] == "invalid_request"
    assert after["backfill"] is None
