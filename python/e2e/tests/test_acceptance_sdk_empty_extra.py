"""A patch's empty ``extra`` through the Python SDK's own paths, with no model call.

``RunTree`` stamps ``extra.runtime`` and its environment metadata on a copy for
the post and patches ``extra: {}``, so the patch must leave the stamp alone. The
last tests pin what no server rule can repair: langsmith-compat 4.2.
"""

from __future__ import annotations

import threading
import uuid
from collections.abc import Iterator
from contextlib import closing
from typing import Any

import langsmith
import pytest
from langsmith import utils as ls_utils
from langsmith.env import get_langchain_env_var_metadata
from langsmith.run_trees import RunTree

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e

REVISION = "rl-012-revision"


@pytest.fixture
def stamped(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    """A revision for the SDK to stamp: it caches what it read from the environment."""
    monkeypatch.setenv("LANGSMITH_REVISION_ID", REVISION)
    get_langchain_env_var_metadata.cache_clear()
    yield
    get_langchain_env_var_metadata.cache_clear()


@pytest.fixture
def uncompressed(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    """The queue path, the only one that combines a post and its patch in the client."""
    monkeypatch.setenv("LANGSMITH_DISABLE_RUN_COMPRESSION", "true")
    ls_utils.get_env_var.cache_clear()
    yield
    ls_utils.get_env_var.cache_clear()


def assert_stamped(stored: Any) -> None:
    assert stored.extra["metadata"]["revision_id"] == REVISION
    assert stored.extra["runtime"]["sdk"].startswith("langsmith-py")


@pytest.mark.parametrize("auto_batch", [True, False])
def test_acceptance_a_flush_between_post_and_patch_keeps_the_stamp(
    orrery_endpoint: str, stamped: None, auto_batch: bool
) -> None:
    project = ls.unique_project("empty-extra")
    with closing(ls.client(orrery_endpoint, auto_batch_tracing=auto_batch)) as client:
        run = RunTree(name="root", inputs={"q": "hi"}, client=client, project_name=project)
        run.post()
        client.flush()
        run.end(outputs={"a": 1})
        run.patch()
        client.flush()
        stored = client.read_run(run.id)
    assert stored.outputs == {"a": 1}
    assert_stamped(stored)
    assert api.run(orrery_endpoint, run.id)["metadata"]["revision_id"] == REVISION


def test_acceptance_traceable_keeps_the_stamp(orrery_endpoint: str, stamped: None) -> None:
    project = ls.unique_project("empty-extra-traceable")
    run_id = uuid.uuid4()
    with closing(ls.client(orrery_endpoint)) as client:

        @langsmith.traceable(name="root", client=client, project_name=project)
        def answer(question: str) -> str:
            return question.upper()

        with langsmith.tracing_context(enabled=True):
            answer("hi", langsmith_extra={"run_id": run_id})
        client.flush()
        stored = client.read_run(run_id)
    assert stored.outputs == {"output": "HI"}
    assert stored.extra["metadata"]["ls_method"] == "traceable"
    assert_stamped(stored)


def test_acceptance_a_callers_empty_extra_changes_nothing_and_a_clear_keeps_the_stamp(
    orrery_endpoint: str, stamped: None
) -> None:
    project = ls.unique_project("empty-extra-clear")
    run_id = uuid.uuid4()
    with closing(ls.client(orrery_endpoint, auto_batch_tracing=False)) as client:
        client.create_run(
            "root",
            {"q": "hi"},
            "chain",
            id=run_id,
            project_name=project,
            extra={"metadata": {"caller": "yes"}},
        )
        client.update_run(run_id, extra={})
        stored = client.read_run(run_id)
        assert stored.extra["metadata"]["caller"] == "yes"
        assert_stamped(stored)
        client.update_run(run_id, extra={"metadata": {}})
        cleared = client.read_run(run_id)
    assert "caller" not in cleared.extra["metadata"]
    assert_stamped(cleared)


def test_limit_a_post_and_patch_of_one_batch_store_the_empty_extra(
    orrery_endpoint: str, stamped: None, uncompressed: None
) -> None:
    project = ls.unique_project("empty-extra-batch")
    with closing(ls.client(orrery_endpoint)) as client:
        queue = client.tracing_queue
        assert queue is not None
        # Both operations wait for the client's thread, so they drain as one batch.
        both_queued = threading.Event()
        get = queue.get

        def held_get(*args: Any, **kwargs: Any) -> Any:
            both_queued.wait()
            return get(*args, **kwargs)

        queue.get = held_get  # type: ignore[method-assign]
        run = RunTree(name="root", inputs={"q": "hi"}, client=client, project_name=project)
        run.post()
        run.end(outputs={"a": 1})
        run.patch()
        both_queued.set()
        client.flush()
        stored = client.read_run(run.id)
    assert stored.outputs == {"a": 1}
    assert stored.extra == {}
