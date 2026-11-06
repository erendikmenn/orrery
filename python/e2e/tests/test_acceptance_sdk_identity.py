"""SDK parent fallback and refusal of conflicting explicit root identities."""

from __future__ import annotations

import datetime as dt
import uuid
from contextlib import closing

import httpx
import pytest

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def test_acceptance_unknown_parent_keeps_link_without_inventing_parent(
    orrery_endpoint: str,
) -> None:
    project = ls.unique_project("missing-parent")
    parent_id, child_id = uuid.uuid4(), uuid.uuid4()
    with closing(ls.client(orrery_endpoint, auto_batch_tracing=False)) as client:
        client.create_run(
            "orphan",
            {"question": "hi"},
            "tool",
            id=child_id,
            parent_run_id=parent_id,
            project_name=project,
        )
        child = client.read_run(child_id)
        assert child.trace_id == child_id
        assert child.parent_run_id == parent_id
        assert child.dotted_order.endswith(str(child_id))
        assert child.dotted_order.split(".")[0].endswith(str(parent_id))
        assert child.inputs == {"question": "hi"}
        assert child.status == "pending"
        assert [row.id for row in client.list_runs(project_name=project)] == [child_id]
        native = api.run(orrery_endpoint, child_id)
        assert native["trace_id"] == str(child_id)
        assert native["parent_run_id"] == str(parent_id)
        assert native["is_root"] is False
        assert native["dotted_order"] is None
        with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
            absent = http.get(f"/api/v1/runs/{parent_id}")
            assert absent.status_code == 404
            assert absent.json()["error"]["code"] == "not_found"
        # A later unrelated root cannot retroactively reparent the stored identity.
        client.create_run("late-parent", {}, "chain", id=parent_id, project_name=project)
        client.update_run(child_id, outputs={"done": True}, end_time=dt.datetime.now(dt.UTC))
        updated = client.read_run(child_id)
        assert updated.trace_id == child_id
        assert updated.parent_run_id == parent_id
        assert updated.dotted_order.endswith(str(child_id))
        assert updated.outputs == {"done": True}
        assert updated.status == "success"
        assert client.read_run(parent_id).trace_id == parent_id


def test_acceptance_conflicting_root_identity_cannot_create_a_second_run(
    orrery_endpoint: str,
) -> None:
    project = ls.unique_project("root-identity")
    run_id, invalid_id = uuid.uuid4(), uuid.uuid4()
    with closing(ls.client(orrery_endpoint, auto_batch_tracing=False)) as client:
        client.create_run("root", {"n": 1}, "chain", id=run_id, project_name=project)
        root = client.read_run(run_id)
        assert root.trace_id == run_id
        assert root.parent_run_id is None
        assert root.dotted_order.endswith(str(run_id))
        with httpx.Client(base_url=orrery_endpoint, timeout=30) as http:
            response = http.post(
                "/langsmith/runs",
                json={
                    "id": str(invalid_id),
                    "name": "conflicting-root",
                    "run_type": "chain",
                    "start_time": dt.datetime.now(dt.UTC).isoformat(),
                    "session_name": project,
                    "trace_id": str(invalid_id),
                    "dotted_order": root.dotted_order,
                },
            )
            assert response.status_code == 422
            assert isinstance(response.json()["detail"], str)
            absent = http.get(f"/api/v1/runs/{invalid_id}")
            assert absent.status_code == 404
            assert absent.json()["error"]["code"] == "not_found"
        assert [row.id for row in client.list_runs(project_name=project)] == [run_id]
        unchanged = client.read_run(run_id)
        assert unchanged.inputs == {"n": 1}
        assert unchanged.dotted_order == root.dotted_order
        assert unchanged.trace_id == root.trace_id
