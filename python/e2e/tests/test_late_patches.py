"""A run in flight at its project's deletion, driven by the real ``RunTree``.

``RunTree.patch`` names its project by name, which is what data model 12.1
row 4 and docs/contracts/langsmith-compat.md section 4.7 decide: the run's
first event fixes its project across the deletion.
"""

from __future__ import annotations

from contextlib import closing

import langsmith
import pytest
from langsmith.run_trees import RunTree

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


def open_run(client: langsmith.Client, project: str) -> RunTree:
    run = RunTree(
        name="in-flight",
        run_type="chain",
        inputs={"question": "hi"},
        project_name=project,
        client=client,
    )
    run.post()
    client.flush()
    return run


def complete(client: langsmith.Client, run: RunTree) -> None:
    run.end(outputs={"answer": 42})
    run.patch()
    client.flush()


def test_late_patch_of_a_deleted_project_creates_no_project(orrery_endpoint: str) -> None:
    project = ls.unique_project("late-miss")
    with closing(ls.client(orrery_endpoint)) as client:
        run = open_run(client, project)
        tombstone = client.read_project(project_name=project).id
        client.delete_project(project_name=project)

        complete(client, run)
        assert not client.has_project(project)
        stored = api.run(orrery_endpoint, run.id)
        assert stored["project_id"] == str(tombstone)
        assert stored["status"] == "success"
        assert client.read_run(run.id).outputs == {"answer": 42}


def test_late_patch_leaves_no_fragment_in_a_recreated_project(orrery_endpoint: str) -> None:
    project = ls.unique_project("late-hit")
    with closing(ls.client(orrery_endpoint)) as client:
        run = open_run(client, project)
        tombstone = client.read_project(project_name=project).id
        client.delete_project(project_name=project)

        # Live traffic brings the name back before the run ends.
        newer = open_run(client, project)
        live = client.read_project(project_name=project).id
        assert live != tombstone

        complete(client, run)
        assert [row.id for row in client.list_runs(project_name=project)] == [newer.id]
        stored = api.run(orrery_endpoint, run.id)
        assert stored["project_id"] == str(tombstone)
        assert stored["status"] == "success"
        assert client.read_run(run.id).outputs == {"answer": 42}

        complete(client, newer)
        stored = api.run(orrery_endpoint, newer.id)
        assert stored["project_id"] == str(live)
        assert stored["status"] == "success"
