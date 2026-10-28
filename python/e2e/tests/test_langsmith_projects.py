"""Projects through the langsmith SDK (docs/contracts/langsmith-compat.md
section 12, test 4): create, read, update, list and delete, a 409 on a
taken name, upserts and null-ignoring updates, cross-checked through
orrery's own API (``/api/v1``).
"""

from __future__ import annotations

import pytest
from langsmith import traceable, tracing_context
from langsmith.utils import LangSmithConflictError, LangSmithNotFoundError

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]


@traceable(name="step")
def step(n: int) -> int:
    return n + 1


def test_projects_are_managed_through_the_sdk(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    name = ls.unique_project("projects")
    workspace = api.get(orrery_endpoint, "/workspaces")["items"][0]["id"]

    created = client.create_project(
        name, description="first", metadata={"team": "a", "stage": "dev"}
    )
    assert created.name == name
    assert str(created.tenant_id) == workspace
    assert created.reference_dataset_id is None
    assert created.metadata == {"team": "a", "stage": "dev"}

    # A taken name is a conflict; an upsert returns the project, updated.
    with pytest.raises(LangSmithConflictError):
        client.create_project(name)
    upserted = client.create_project(name, description="upserted", upsert=True)
    assert upserted.id == created.id
    assert upserted.description == "upserted"

    # Reads by name and id; the stats count the project's traces.
    with tracing_context(enabled=True, client=client, project_name=name):
        for n in range(2):
            step(n)
    client.flush()
    by_name = client.read_project(project_name=name)
    assert by_name.id == created.id
    with_stats = client.read_project(project_id=str(created.id), include_stats=True)
    assert with_stats.run_count == 2
    assert with_stats.last_run_start_time is not None
    assert with_stats.latency_p50 is not None
    assert client.has_project(name)
    assert not client.has_project(ls.unique_project("missing"))
    with pytest.raises(LangSmithNotFoundError):
        client.read_project(project_name=ls.unique_project("missing"))

    # Updates ignore what they leave unset (the SDK sends nulls).
    renamed = client.update_project(created.id, description="second")
    assert renamed.name == name
    assert renamed.description == "second"
    assert renamed.metadata == {"team": "a", "stage": "dev"}
    retagged = client.update_project(created.id, metadata={"team": "b"})
    assert retagged.description == "second"
    assert retagged.metadata == {"team": "b"}
    other = client.create_project(ls.unique_project("projects-other"))
    with pytest.raises(LangSmithConflictError):
        client.update_project(other.id, name=name)

    # Lists, by name substring, ids and metadata.
    prefix = name.rsplit("-", 1)[0]
    listed = {project.id for project in client.list_projects(name_contains=prefix)}
    assert created.id in listed
    by_ids = list(client.list_projects(project_ids=[created.id, other.id]))
    assert {project.id for project in by_ids} == {created.id, other.id}
    by_metadata = list(client.list_projects(metadata={"team": "b"}, name_contains=prefix))
    assert [project.id for project in by_metadata] == [created.id]
    assert next(iter(client.list_projects(name=name, limit=1))).id == created.id

    # orrery's API sees the same project.
    stored = api.project(orrery_endpoint, created.id)
    assert (stored["name"], stored["description"]) == (name, "second")
    assert stored["metadata"] == {"team": "b"}
    assert stored["last_run_start_time"] is not None

    # Deleted: gone for the SDK and the API; the name is free again.
    client.delete_project(project_name=name)
    with pytest.raises(LangSmithNotFoundError):
        client.read_project(project_id=str(created.id))
    with pytest.raises(api.ApiError) as missing:
        api.project(orrery_endpoint, created.id)
    assert missing.value.status == 404
    again = client.create_project(name)
    assert again.id != created.id
    client.delete_project(project_id=str(other.id))
    client.delete_project(project_id=str(again.id))
    assert not client.has_project(name)


def test_a_project_traced_again_right_after_its_deletion_lists_the_new_runs(
    orrery_endpoint: str,
) -> None:
    """Deleting a project and tracing into its name again at once (common
    in test fixtures and eval scripts): the new runs go to a new project of
    that name and are listed there, never into the deleted one."""
    client = ls.client(orrery_endpoint)
    name = ls.unique_project("retrace")
    with tracing_context(enabled=True, client=client, project_name=name):
        step(1)
    client.flush()
    deleted = client.read_project(project_name=name)
    client.delete_project(project_name=name)
    assert not client.has_project(name)
    with tracing_context(enabled=True, client=client, project_name=name):
        step(2)
    client.flush()
    reborn = client.read_project(project_name=name)
    assert reborn.id != deleted.id
    runs = list(client.list_runs(project_name=name))
    assert [run.inputs for run in runs] == [{"n": 2}]
    assert all(run.session_id == reborn.id for run in runs)
