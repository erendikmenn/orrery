"""B-2 black-box acceptance on real HTTP, with SDK-validated immediate reads."""

from __future__ import annotations

import datetime as dt
import json
import uuid
from contextlib import closing
from typing import Any

import httpx
import pytest

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = [pytest.mark.e2e, pytest.mark.filterwarnings("ignore::DeprecationWarning")]


def run(project: str, **fields: Any) -> dict[str, Any]:
    now = dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)
    run_id = uuid.uuid4()
    return {
        "id": str(run_id),
        "trace_id": str(run_id),
        "dotted_order": ls.dotted_order_segment(now, run_id),
        "start_time": now.isoformat(),
        "name": "acceptance",
        "run_type": "chain",
        "session_name": project,
        "inputs": {"question": "boundary"},
        **fields,
    }


def send_batch(http: httpx.Client, wire: str, posts: list[dict[str, Any]]) -> httpx.Response:
    if wire == "batch":
        return http.post("/langsmith/runs/batch", json={"post": posts})
    return http.post(
        "/langsmith/runs/multipart",
        files=[
            (f"post.{post['id']}", (None, json.dumps(post).encode(), "application/json"))
            for post in posts
        ],
    )


@pytest.mark.parametrize("wire", ["batch", "multipart"])
def test_acceptance_acknowledged_runs_are_immediately_readable(
    orrery_endpoint: str, wire: str
) -> None:
    """ING-015: no polling; SDK detail/query and native detail agree after 202."""
    project = ls.unique_project("acceptance-read")
    payload = run(project, outputs={"answer": "stored"}, child_runs=[], future_field="ignored")
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        response = send_batch(http, wire, [payload])
        assert response.status_code == 202
        detail = client.read_run(payload["id"])
        assert detail.inputs == payload["inputs"]
        assert detail.outputs == payload["outputs"]
        assert detail.name == payload["name"]
        queried = list(client.list_runs(project_name=project))
        assert [str(item.id) for item in queried] == [payload["id"]]
        assert queried[0].outputs == detail.outputs
        native = api.run(orrery_endpoint, payload["id"])
        assert api.value(native, "inputs") == detail.inputs
        assert api.value(native, "outputs") == detail.outputs
        assert native["project_id"] == str(detail.session_id)
        assert "future_field" not in native


@pytest.mark.parametrize("wire", ["batch", "multipart"])
def test_acceptance_unknown_project_and_duplicate_batch_have_no_error_status(
    orrery_endpoint: str, wire: str
) -> None:
    """ING-011/037: unknown IDs drop; duplicate creates don't replace the winner."""
    project = ls.unique_project("acceptance-project")
    good = run(project)
    bad = run(project, session_id=str(uuid.uuid4()))
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        response = send_batch(http, wire, [good, bad])
        assert response.status_code == 202
        assert [str(r.id) for r in client.list_runs(project_name=project)] == [good["id"]]
        missing = http.get(f"/langsmith/runs/{bad['id']}")
        assert missing.status_code == 404
        assert isinstance(missing.json()["detail"], str)
        duplicate = {**good, "inputs": {"must": "not replace original"}}
        response = send_batch(http, wire, [duplicate])
        assert response.status_code == 202
        assert client.read_run(good["id"]).inputs == good["inputs"]
        single = run(project, session_id=str(uuid.uuid4()))
        response = http.post("/langsmith/runs", json=single)
        assert response.status_code == 422
        assert isinstance(response.json()["detail"], str)
        assert http.get(f"/langsmith/runs/{single['id']}").status_code == 404
        assert [str(r.id) for r in client.list_runs(project_name=project)] == [good["id"]]


def test_acceptance_session_id_wins_and_address_does_not_route(orrery_endpoint: str) -> None:
    """ING-028/037: ID beats name; client address does not choose the project."""
    with (
        closing(ls.client(orrery_endpoint)) as client,
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
    ):
        selected = client.create_project(ls.unique_project("acceptance-selected"))
        ignored_name = ls.unique_project("acceptance-ignored")
        payload = run(ignored_name, session_id=str(selected.id), address="https://invalid.test")
        response = http.post("/langsmith/runs", json=payload)
        assert response.status_code == 202
        assert client.read_run(payload["id"]).session_id == selected.id
        assert not client.has_project(project_name=ignored_name)
        assert [str(r.id) for r in client.list_runs(project_id=selected.id)] == [payload["id"]]


@pytest.mark.parametrize("wire", ["single", "batch", "multipart"])
def test_acceptance_project_name_byte_boundary(orrery_endpoint: str, wire: str) -> None:
    """LIM-012/ING-038: 1024 bytes accepted; 1025 and NUL have no stored run."""
    prefix = ls.unique_project("acceptance-name")
    name = prefix + "x" * (1024 - len(prefix.encode()))
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        for value, valid in [(name, True), (name + "x", False), (name[:20] + "\x00", False)]:
            payload = run(value)
            response = (
                http.post("/langsmith/runs", json=payload)
                if wire == "single"
                else send_batch(http, wire, [payload])
            )
            assert response.status_code == (422 if wire == "single" and not valid else 202)
            if valid:
                detail = client.read_run(payload["id"])
                assert detail.inputs == payload["inputs"]
                assert client.read_project(project_name=name).id == detail.session_id
            else:
                read = http.get(f"/langsmith/runs/{payload['id']}")
                assert read.status_code == 404
                assert isinstance(read.json()["detail"], str)
        assert len(list(client.list_runs(project_name=name))) == 1


def test_acceptance_query_page_cap_and_cursor_under_new_arrivals(orrery_endpoint: str) -> None:
    """LIM-027/QRY-007: cap at 100, and later arrivals don't duplicate older pages."""
    project = ls.unique_project("acceptance-pages")
    posts = [run(project) for _ in range(103)]
    expected = {post["id"] for post in posts}
    with (
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
        closing(ls.client(orrery_endpoint)) as client,
    ):
        response = send_batch(http, "batch", posts)
        assert response.status_code == 202
        project_id = str(client.read_project(project_name=project).id)
        for limit in [0, 100, 101, 500]:
            page = http.post(
                "/langsmith/runs/query", json={"session": [project_id], "limit": limit}
            )
            assert page.status_code == 200
            assert len(page.json()["runs"]) == 100
            assert {r["id"] for r in page.json()["runs"]} <= expected
        # The native cursor's documented stable ordering, using a tiny page.
        now = dt.datetime.now(dt.UTC)
        query: dict[str, Any] = {
            "project_ids": [project_id],
            "time_range": {
                "from": (now - dt.timedelta(days=1)).isoformat(),
                "to": (now + dt.timedelta(hours=1)).isoformat(),
            },
            "limit": 2,
        }
        first = http.post("/api/v1/runs/query", json=query)
        assert first.status_code == 200
        seen = [r["id"] for r in first.json()["items"]]
        query["cursor"] = first.json()["next_cursor"]
        newer = run(project)
        assert send_batch(http, "batch", [newer]).status_code == 202
        for _ in range(60):
            page = http.post("/api/v1/runs/query", json=query)
            assert page.status_code == 200
            seen.extend(r["id"] for r in page.json()["items"])
            query["cursor"] = page.json()["next_cursor"]
            if query["cursor"] is None:
                break
        assert query["cursor"] is None
        assert len(seen) == len(set(seen)) == 103
        assert set(seen) == expected
        assert newer["id"] not in seen
