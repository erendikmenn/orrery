"""LangSmith SDK tracing against orrery (docs/contracts/langsmith-compat.md
section 12, tests 1, 2, 3, 7, 8, the Python half of 11, and the
end-before-start half of 9).

Runs are read back with the SDK's own ``read_run`` (``GET /runs/{id}``)
and ``list_runs`` (``POST /runs/query``), and through orrery's own API
(``/api/v1``).
"""

from __future__ import annotations

import datetime
import json
import subprocess
import sys
import textwrap
import uuid
from typing import Any

import pytest
from langsmith import Client, traceable, tracing_context
from langsmith.run_trees import RunTree
from langsmith.utils import LangSmithNotFoundError

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    # read_run is deprecated in favour of the v2 resources orrery does not
    # emulate (langsmith-compat section 3).
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]

USAGE = {"input_tokens": 7, "output_tokens": 3, "total_tokens": 10}


@traceable(run_type="llm", name="fake-llm")
def fake_llm(prompt: str) -> dict[str, Any]:
    return {"text": f"echo {prompt}", "usage_metadata": USAGE}


@traceable(name="pipeline")
def pipeline(question: str, llm_id: uuid.UUID) -> str:
    answer: str = fake_llm(question, langsmith_extra={"run_id": llm_id})["text"]
    return answer


def trace_pipeline(client: Client, project: str) -> tuple[uuid.UUID, uuid.UUID]:
    """Traces one pipeline run with a child LLM run; returns their ids."""
    root_id, llm_id = uuid.uuid4(), uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        assert pipeline("hi", llm_id, langsmith_extra={"run_id": root_id}) == "echo hi"
    client.flush()
    return root_id, llm_id


def assert_nested(client: Client, endpoint: str, root_id: uuid.UUID, llm_id: uuid.UUID) -> None:
    root = client.read_run(root_id)
    llm = client.read_run(llm_id)
    assert root.name == "pipeline"
    assert root.run_type == "chain"
    assert root.status == "success"
    assert root.trace_id == root_id
    assert root.parent_run_id is None
    assert root.inputs["question"] == "hi"
    assert root.outputs == {"output": "echo hi"}
    assert root.end_time is not None

    assert llm.name == "fake-llm"
    assert llm.run_type == "llm"
    assert llm.status == "success"
    assert llm.trace_id == root_id
    assert llm.parent_run_id == root_id
    assert llm.parent_run_ids == [root_id]
    assert llm.dotted_order.startswith(root.dotted_order + ".")
    assert llm.dotted_order.endswith(str(llm_id))
    assert llm.session_id == root.session_id
    assert (llm.prompt_tokens, llm.completion_tokens, llm.total_tokens) == (7, 3, 10)
    assert llm.outputs is not None
    assert llm.outputs["usage_metadata"] == USAGE
    assert_nested_in_api(endpoint, root_id, llm_id, str(root.session_id))


def assert_nested_in_api(
    endpoint: str, root_id: uuid.UUID, llm_id: uuid.UUID, project_id: str
) -> None:
    """The same trace through the orrery API: run detail, the trace tree
    and the project's runs."""
    root = api.run(endpoint, root_id, trace_id=root_id)
    llm = api.run(endpoint, llm_id)
    assert (root["name"], root["run_type"], root["status"]) == ("pipeline", "chain", "success")
    assert root["is_root"] is True
    assert root["project_id"] == project_id
    assert api.value(root, "inputs")["question"] == "hi"
    assert api.value(root, "outputs") == {"output": "echo hi"}
    assert (llm["name"], llm["run_type"], llm["status"]) == ("fake-llm", "llm", "success")
    assert llm["trace_id"] == str(root_id)
    assert llm["parent_run_id"] == str(root_id)
    assert (llm["prompt_tokens"], llm["completion_tokens"], llm["total_tokens"]) == (7, 3, 10)
    assert llm["usage_details"]["input_tokens"] == 7
    assert llm["dotted_order"].startswith(root["dotted_order"] + ".")
    tree = api.trace(endpoint, root_id)
    assert tree["run_count"] == 2
    assert [(r["id"], r["depth"]) for r in tree["runs"]] == [(str(root_id), 0), (str(llm_id), 1)]
    assert tree["total_tokens"] == 10
    runs = api.query_runs(endpoint, project_id)
    assert {str(root_id), str(llm_id)} <= {r["id"] for r in runs}
    roots = api.query_runs(endpoint, project_id, root_only=True)
    assert str(llm_id) not in {r["id"] for r in roots}


def test_traceable_nested_runs_over_zstd_multipart(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    root_id, llm_id = trace_pipeline(client, ls.unique_project("nested"))
    # /info enabled zstd: the SDK sent its batches as compressed multipart.
    assert client.compressed_traces is not None
    assert client.info.batch_ingest_config["use_multipart_endpoint"] is True
    assert_nested(client, orrery_endpoint, root_id, llm_id)


def test_runs_batch_is_the_fallback_without_multipart(orrery_endpoint: str) -> None:
    info = ls.client(orrery_endpoint).info.model_dump()
    info["batch_ingest_config"]["use_multipart_endpoint"] = False
    client = ls.client(orrery_endpoint, info=info)
    assert client.info.batch_ingest_config["use_multipart_endpoint"] is False
    root_id, llm_id = trace_pipeline(client, ls.unique_project("batch"))
    assert_nested(client, orrery_endpoint, root_id, llm_id)


def test_non_batched_creates_updates_and_duplicates(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint, auto_batch_tracing=False)
    project = ls.unique_project("single")
    root_id, llm_id = trace_pipeline(client, project)
    assert_nested(client, orrery_endpoint, root_id, llm_id)

    # A duplicate POST /runs is answered 409, which Python ignores.
    run_id = uuid.uuid4()
    for _ in range(2):
        client.create_run("dup", {"n": 1}, "chain", id=run_id, project_name=project)
    status, body = ls.post_json(
        f"{ls.langsmith_url(orrery_endpoint)}/runs",
        {
            "id": str(run_id),
            "name": "dup",
            "run_type": "chain",
            "start_time": datetime.datetime.now(datetime.UTC).isoformat(),
        },
    )
    assert status == 409
    assert isinstance(body["detail"], str)

    # A manual child that names only its parent lands in its trace.
    parent_id, child_id = uuid.uuid4(), uuid.uuid4()
    client.create_run("manual-parent", {"q": 1}, "chain", id=parent_id, project_name=project)
    client.create_run(
        "manual-child",
        {"q": 2},
        "tool",
        id=child_id,
        parent_run_id=parent_id,
        project_name=project,
    )
    client.update_run(
        child_id, outputs={"done": True}, end_time=datetime.datetime.now(datetime.UTC)
    )
    parent = client.read_run(parent_id)
    child = client.read_run(child_id)
    assert child.trace_id == parent_id
    assert child.parent_run_id == parent_id
    assert child.dotted_order.startswith(parent.dotted_order + ".")
    assert child.session_id == parent.session_id
    assert child.status == "success"
    assert child.outputs == {"done": True}
    stored = api.run(orrery_endpoint, child_id)
    assert stored["trace_id"] == str(parent_id)
    assert stored["parent_run_id"] == str(parent_id)
    # The duplicate create stored one run.
    runs = api.query_runs(orrery_endpoint, str(parent.session_id))
    assert [r["id"] for r in runs].count(str(run_id)) == 1


CHILD_PROCESS = textwrap.dedent(
    """
    import json
    import sys

    import langsmith
    from langsmith import traceable, tracing_context
    from langsmith.run_helpers import get_current_run_tree

    headers = json.loads(sys.argv[1])
    client = langsmith.Client(api_key=None)

    @traceable(name="backend", run_type="tool")
    def backend():
        return {"child": str(get_current_run_tree().id)}

    with tracing_context(enabled=True, client=client, parent=headers):
        print(json.dumps(backend()))
    client.flush()
    """
)


def test_a_child_from_another_process_arrives_before_its_parent(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("distributed")
    parent = RunTree(
        name="frontend",
        run_type="chain",
        inputs={"q": "distributed"},
        client=client,
        project_name=project,
    )
    headers = parent.to_headers()
    assert "langsmith-trace" in headers
    result = subprocess.run(
        [sys.executable, "-c", CHILD_PROCESS, json.dumps(headers)],
        env=ls.subprocess_env(orrery_endpoint, project),
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    )
    child_id = uuid.UUID(json.loads(result.stdout.strip().splitlines()[-1])["child"])
    # The child is stored, under a placeholder parent, before the parent
    # is sent at all.
    early = client.read_run(child_id)
    assert early.trace_id == parent.id
    assert early.parent_run_id == parent.id

    parent.post()
    parent.end(outputs={"answer": 1})
    parent.patch()
    client.flush()
    stored_parent = client.read_run(parent.id)
    child = client.read_run(child_id)
    assert stored_parent.status == "success"
    assert child.dotted_order.startswith(stored_parent.dotted_order + ".")
    assert child.session_id == stored_parent.session_id
    tree = api.trace(orrery_endpoint, parent.id)
    assert [(r["id"], r["depth"], r["placeholder"]) for r in tree["runs"]] == [
        (str(parent.id), 0, False),
        (str(child_id), 1, False),
    ]


def manual_create(client: Client, project: str) -> tuple[uuid.UUID, str, datetime.datetime]:
    """``create_run(..., project_name=project)`` with its own trace id and
    dotted_order, so the SDK batches it."""
    run_id = uuid.uuid4()
    start = datetime.datetime.now(datetime.UTC)
    dotted_order = ls.dotted_order_segment(start, run_id)
    client.create_run(
        "manual",
        {"q": 1},
        "chain",
        id=run_id,
        trace_id=run_id,
        dotted_order=dotted_order,
        start_time=start,
        project_name=project,
    )
    return run_id, dotted_order, start


def manual_update(client: Client, run_id: uuid.UUID, dotted_order: str) -> None:
    """A batched ``update_run`` that names no project."""
    client.update_run(
        run_id,
        trace_id=run_id,
        dotted_order=dotted_order,
        outputs={"done": True},
        end_time=datetime.datetime.now(datetime.UTC),
    )


def test_updates_without_project_join_their_create(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("update-project")
    # A reference run in the project.
    reference = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        fake_llm("ref", langsmith_extra={"run_id": reference})
    client.flush()
    project_id = client.read_run(reference).session_id

    # In the same batch, and in separate batches.
    same, same_order, _ = manual_create(client, project)
    manual_update(client, same, same_order)
    client.flush()
    separate, separate_order, _ = manual_create(client, project)
    client.flush()
    manual_update(client, separate, separate_order)
    client.flush()

    for run_id in (same, separate):
        run = client.read_run(run_id)
        assert run.session_id == project_id, run_id
        assert run.status == "success"
        assert run.inputs == {"q": 1}
        assert run.outputs == {"done": True}
        stored = api.run(orrery_endpoint, run_id)
        assert stored["project_id"] == str(project_id)
        assert stored["status"] == "success"


def test_nul_is_kept_and_a_bad_operation_drops_alone(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("json")
    good = uuid.uuid4()
    bad = uuid.uuid4()
    start = datetime.datetime.now(datetime.UTC)
    with tracing_context(enabled=True, client=client, project_name=project):
        fake_llm(
            "pdf text a\x00b",
            langsmith_extra={"run_id": good, "metadata": {"source": "ocr\x00scan"}},
        )
    # In the same batch: a create whose dotted_order names another run.
    client.create_run(
        "bad",
        {"q": 1},
        "chain",
        id=bad,
        trace_id=bad,
        dotted_order=ls.dotted_order_segment(start, uuid.uuid4()),
        project_name=project,
    )
    client.flush()
    run = client.read_run(good)
    assert run.inputs["prompt"] == "pdf text a\x00b"
    assert run.extra is not None
    assert run.extra["metadata"]["source"] == "ocr\x00scan"
    with pytest.raises(LangSmithNotFoundError):
        client.read_run(bad)
    stored = api.run(orrery_endpoint, good)
    assert api.value(stored, "inputs")["prompt"] == "pdf text a\x00b"
    assert stored["metadata"]["source"] == "ocr\x00scan"
    with pytest.raises(api.ApiError) as missing:
        api.run(orrery_endpoint, bad)
    assert missing.value.status == 404


def test_a_run_whose_end_arrived_first_lists_and_reads_back(orrery_endpoint: str) -> None:
    """Contract test 9: the end of a child run arrives before its start;
    ``list_runs`` and ``read_run`` validate every row before and after the
    start arrives, and ``dotted_order`` follows the parent chain."""
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("end-first")
    root_id, child_id = uuid.uuid4(), uuid.uuid4()
    start = datetime.datetime.now(datetime.UTC)
    root_order = ls.dotted_order_segment(start, root_id)
    child_start = start + datetime.timedelta(milliseconds=5)
    child_order = f"{root_order}.{ls.dotted_order_segment(child_start, child_id)}"
    client.create_run(
        "root",
        {"q": "end first"},
        "chain",
        id=root_id,
        trace_id=root_id,
        dotted_order=root_order,
        start_time=start,
        project_name=project,
    )
    # The child's end, alone: a batched patch naming its project.
    client.update_run(
        child_id,
        trace_id=root_id,
        parent_run_id=root_id,
        dotted_order=child_order,
        session_name=project,
        outputs={"answer": 42},
        end_time=child_start + datetime.timedelta(milliseconds=20),
    )
    client.flush()
    early = {run.id: run for run in client.list_runs(project_name=project)}
    assert set(early) == {root_id, child_id}
    assert (early[child_id].name, early[child_id].run_type) == ("", "chain")
    assert early[child_id].outputs == {"answer": 42}
    assert early[child_id].dotted_order == child_order
    assert client.read_run(child_id).status == "success"

    # Then its start.
    client.create_run(
        "child",
        {"q": "late start"},
        "tool",
        id=child_id,
        trace_id=root_id,
        parent_run_id=root_id,
        dotted_order=child_order,
        start_time=child_start,
        project_name=project,
    )
    client.flush()
    runs = {run.id: run for run in client.list_runs(project_name=project)}
    child = runs[child_id]
    assert (child.name, child.run_type, child.status) == ("child", "tool", "success")
    assert child.inputs == {"q": "late start"}
    assert child.outputs == {"answer": 42}
    assert child.dotted_order.startswith(runs[root_id].dotted_order + ".")
    assert child.parent_run_ids == [root_id]
    assert [run.id for run in client.list_runs(project_name=project, is_root=True)] == [root_id]
    stored = api.run(orrery_endpoint, child_id)
    assert (stored["name"], stored["event_count"]) == ("child", 2)


def test_list_runs_pages_up_to_a_limit_over_the_page_size(orrery_endpoint: str) -> None:
    """``list_runs(limit=n)`` sends ``n`` as the page size of
    ``POST /runs/query`` and stops at ``n`` itself: a limit over orrery's
    page size of 100 is a full page, and the SDK pages on with the cursor."""
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("big-limit")
    start = datetime.datetime.now(datetime.UTC) - datetime.timedelta(minutes=1)
    runs = []
    for i in range(130):
        run_id = uuid.uuid4()
        at = start + datetime.timedelta(milliseconds=i)
        runs.append(
            {
                "id": run_id,
                "trace_id": run_id,
                "dotted_order": ls.dotted_order_segment(at, run_id),
                "name": f"run-{i}",
                "run_type": "chain",
                "start_time": at,
                "end_time": at + datetime.timedelta(milliseconds=1),
                "inputs": {"i": i},
                "outputs": {},
                "session_name": project,
            }
        )
    client.batch_ingest_runs(create=runs)
    client.flush()
    listed = list(client.list_runs(project_name=project, limit=120))
    assert len({run.id for run in listed}) == 120
    assert {run.id for run in client.list_runs(project_name=project, limit=500)} == {
        run["id"] for run in runs
    }


@traceable(name="deep")
def deep(payload: dict[str, Any]) -> int:
    return 1


def test_deeply_nested_inputs_read_back_intact(orrery_endpoint: str) -> None:
    """Inputs nested deeper than serde_json's limit of 128 levels (the
    SDK's orjson writes up to 254) are stored and read back whole."""
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("deep")
    payload: dict[str, Any] = {"k": 1}
    for _ in range(200):
        payload = {"k": payload}
    run_id = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        deep(payload, langsmith_extra={"run_id": run_id})
    client.flush()
    run = client.read_run(run_id)
    assert run.status == "success"
    assert run.inputs == {"payload": payload}
