# ruff: noqa: PT017, PT018, UP017 -- a plain script for SDK cells on Python 3.10 and later
"""The compat core suite (RB 6.2): what every LangSmith SDK version must do
against orrery, without a model and without a version-specific API.

Run by `python -m tools.compat` inside one matrix cell's environment (its own
`langsmith` version and Python), never by the root test runner:

    python core_suite.py --endpoint http://127.0.0.1:<port> --out result.json

Every check writes through the SDK of the cell and reads back through orrery's
own `/api/v1` (one oracle for every version) and, where the version has it, the
SDK's own read. A check the version cannot express (an API it predates) is
`unsupported` with the missing name; the matrix's xfail map must list it.
Covers contract tests 1-5 and 7-12 of `docs/contracts/langsmith-compat.md`
(12 without its LLM judge) and `evaluate()` with a deterministic target and a
code evaluator.
"""

from __future__ import annotations

import argparse
import datetime
import inspect
import json
import os
import sys
import time
import traceback
import urllib.request
import uuid
from collections.abc import Callable
from typing import Any

import langsmith
from langsmith import Client, traceable

try:
    from langsmith import tracing_context
except ImportError:  # older versions
    tracing_context = None

ENDPOINT = ""
RESULTS: dict[str, dict[str, Any]] = {}


class Unsupported(Exception):
    """The SDK version has no API for this check."""


def api(method: str, path: str, body: Any = None) -> Any:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        f"{ENDPOINT}/api/v1{path}",
        data=data,
        method=method,
        headers={"Content-Type": "application/json", "Accept": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        raw = response.read()
    return json.loads(raw) if raw else None


def run_detail(run_id: Any) -> dict[str, Any]:
    return api("GET", f"/runs/{run_id}")  # type: ignore[no-any-return]


def wait(what: str, probe: Callable[[], Any], timeout: float = 30) -> Any:
    deadline = time.monotonic() + timeout
    last: Exception | None = None
    while time.monotonic() < deadline:
        try:
            value = probe()
            if value:
                return value
        except Exception as error:  # not visible yet
            last = error
        time.sleep(0.3)
    raise AssertionError(f"{what} not visible: {last!r}")


def value(detail: dict[str, Any], field: str) -> Any:
    entry = detail[field]
    return entry["value"] if isinstance(entry, dict) and "value" in entry else entry


def client(**kwargs: Any) -> Client:
    return Client(api_url=f"{ENDPOINT}/langsmith", api_key=None, **kwargs)


def check(name: str) -> Callable[[Callable[[], None]], Callable[[], None]]:
    def register(function: Callable[[], None]) -> Callable[[], None]:
        CHECKS[name] = function
        return function

    return register


CHECKS: dict[str, Callable[[], None]] = {}


def project_name(name: str) -> str:
    return f"compat-{name}-{uuid.uuid4().hex[:8]}"


def traced(
    run_client: Client,
    project: str,
    function: Callable[..., Any],
    *args: Any,
    run_id: uuid.UUID,
    **kwargs: Any,
) -> Any:
    extra = {"run_id": run_id, "project_name": project, "client": run_client}
    if tracing_context is not None:
        with tracing_context(enabled=True, client=run_client, project_name=project):
            return function(*args, langsmith_extra=extra, **kwargs)
    os.environ["LANGSMITH_TRACING"] = "true"
    return function(*args, langsmith_extra=extra, **kwargs)


@check("c01-traceable-tree-with-usage")
def traceable_tree() -> None:
    run_client = client()
    project = project_name("c01")

    @traceable(run_type="llm", name="model")
    def model(prompt: str) -> dict[str, Any]:
        return {
            "choices": [{"message": {"role": "assistant", "content": prompt.upper()}}],
            "usage_metadata": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18},
        }

    @traceable(run_type="chain", name="agent")
    def agent(question: str) -> str:
        return str(model(question)["choices"][0]["message"]["content"])

    root = uuid.uuid4()
    assert traced(run_client, project, agent, "hello", run_id=root) == "HELLO"
    run_client.flush() if hasattr(run_client, "flush") else time.sleep(2)
    detail = wait("the root run", lambda: run_detail(root))
    assert detail["name"] == "agent" and detail["run_type"] == "chain", detail
    assert value(detail, "inputs") == {"question": "hello"}, detail["inputs"]
    assert value(detail, "outputs") == {"output": "HELLO"}, detail["outputs"]
    assert detail["status"] == "success", detail["status"]
    tree = wait(
        "the child run",
        lambda: [r for r in api("GET", f"/traces/{root}")["runs"] if r["name"] == "model"],
    )
    child = run_detail(tree[0]["id"])
    assert child["parent_run_id"] == str(root), child
    tokens = (child.get("prompt_tokens"), child.get("completion_tokens"), child.get("total_tokens"))
    assert tokens == (11, 7, 18), tokens


@check("c03-manual-create-update-and-duplicate")
def manual_runs() -> None:
    run_client = client()
    project = project_name("c03")
    run_id = uuid.uuid4()
    start = datetime.datetime.now(datetime.timezone.utc)
    run_client.create_run(
        name="manual",
        inputs={"a": 1},
        run_type="chain",
        id=run_id,
        project_name=project,
        start_time=start,
    )
    run_client.update_run(
        run_id, outputs={"b": 2}, end_time=start + datetime.timedelta(milliseconds=250)
    )
    # A duplicate create of the same id: accepted or 409, never a changed run.
    try:
        run_client.create_run(
            name="manual-again",
            inputs={"a": 9},
            run_type="chain",
            id=run_id,
            project_name=project,
            start_time=start,
        )
    except Exception as error:  # a 409 surfaces as an SDK conflict error
        assert "409" in str(error) or "onflict" in type(error).__name__, error
    if hasattr(run_client, "flush"):
        run_client.flush()
    detail = wait(
        "the manual run",
        lambda: (d := run_detail(run_id)) and value(d, "outputs") == {"b": 2} and d,
    )
    assert detail["name"] == "manual" and value(detail, "inputs") == {"a": 1}, detail
    assert detail["status"] == "success", detail


@check("c04-projects")
def projects() -> None:
    run_client = client()
    name = project_name("c04")
    created = run_client.create_project(name, description="compat")
    read = run_client.read_project(project_name=name)
    assert str(read.id) == str(created.id) and read.name == name
    listed = [p.name for p in run_client.list_projects(name_contains="compat-c04")]
    assert name in listed, listed
    try:
        run_client.create_project(name)
        raise AssertionError("a duplicate project name was accepted")
    except Exception as error:
        assert "409" in str(error) or "onflict" in type(error).__name__ or "exists" in str(error), (
            error
        )
    run_client.delete_project(project_name=name)
    status = 0
    try:
        api("GET", f"/projects/{created.id}")
    except urllib.error.HTTPError as error:
        status = error.code
    assert status == 404, status


@check("c05-datasets-examples-versions")
def datasets() -> None:
    run_client = client()
    dataset = run_client.create_dataset(project_name("c05"), description="compat")
    inputs = [{"q": f"q{i}"} for i in range(4)]
    outputs = [{"a": f"a{i}"} for i in range(4)]
    parameters = inspect.signature(run_client.create_examples).parameters
    if "inputs" in parameters:
        run_client.create_examples(inputs=inputs, outputs=outputs, dataset_id=dataset.id)
    else:
        run_client.create_examples(
            dataset_id=dataset.id,
            examples=[{"inputs": i, "outputs": o} for i, o in zip(inputs, outputs, strict=True)],
        )
    examples = list(run_client.list_examples(dataset_id=dataset.id))
    assert sorted(e.inputs["q"] for e in examples) == ["q0", "q1", "q2", "q3"]
    first_version = max(v.as_of for v in run_client.list_dataset_versions(dataset_id=dataset.id))
    run_client.update_example(examples[0].id, outputs={"a": "revised"})
    old = {
        str(e.id): e.outputs
        for e in run_client.list_examples(dataset_id=dataset.id, as_of=first_version)
    }
    new = {str(e.id): e.outputs for e in run_client.list_examples(dataset_id=dataset.id)}
    assert old[str(examples[0].id)] != {"a": "revised"}
    assert new[str(examples[0].id)] == {"a": "revised"}
    served = api("GET", f"/datasets/{dataset.id}/examples")
    assert len(served["items"]) == 4, served


@check("c07-child-before-parent")
def child_first() -> None:
    run_client = client(auto_batch_tracing=False)
    project = project_name("c07")
    parent, child = uuid.uuid4(), uuid.uuid4()
    start = datetime.datetime.now(datetime.timezone.utc)
    stamp = start.strftime("%Y%m%dT%H%M%S%fZ")
    later = (start + datetime.timedelta(milliseconds=1)).strftime("%Y%m%dT%H%M%S%fZ")
    run_client.create_run(
        name="child",
        inputs={},
        run_type="tool",
        id=child,
        project_name=project,
        parent_run_id=parent,
        trace_id=parent,
        dotted_order=f"{stamp}{parent}.{later}{child}",
        start_time=start + datetime.timedelta(milliseconds=1),
    )
    run_client.create_run(
        name="parent",
        inputs={},
        run_type="chain",
        id=parent,
        project_name=project,
        trace_id=parent,
        dotted_order=f"{stamp}{parent}",
        start_time=start,
    )
    tree = wait(
        "the tree", lambda: (t := api("GET", f"/traces/{parent}")) and len(t["runs"]) == 2 and t
    )
    by_id = {r["id"]: r for r in tree["runs"]}
    assert by_id[str(child)]["parent_run_id"] == str(parent), by_id


@check("c08-parent-without-trace-id")
def parent_only() -> None:
    run_client = client(auto_batch_tracing=False)
    project = project_name("c08")
    parent, child = uuid.uuid4(), uuid.uuid4()
    run_client.create_run(
        name="parent", inputs={}, run_type="chain", id=parent, project_name=project
    )
    run_client.create_run(
        name="child",
        inputs={},
        run_type="tool",
        id=child,
        project_name=project,
        parent_run_id=parent,
    )
    run_client.update_run(
        child, outputs={"x": 1}, end_time=datetime.datetime.now(datetime.timezone.utc)
    )
    detail = wait("the child", lambda: run_detail(child))
    assert detail["trace_id"] == str(parent) and detail["parent_run_id"] == str(parent), detail


@check("c09-json-edge-cases")
def json_edges() -> None:
    run_client = client()
    project = project_name("c09")
    nested: Any = "leaf"
    for _ in range(200):
        nested = {"n": nested}
    payload = {
        "nul": "a\u0000b",
        "unicode": "çğış ✓ 𝄞",
        "big": "x" * (70 * 1024),
        "nested": nested,
        "number": 12345678901234567,
        "float": 0.1,
    }
    run_id = uuid.uuid4()

    @traceable(name="edges")
    def edges(data: dict[str, Any]) -> int:
        return 1

    traced(run_client, project, edges, payload, run_id=run_id)
    if hasattr(run_client, "flush"):
        run_client.flush()
    detail = wait("the run", lambda: run_detail(run_id))
    inputs = detail["inputs"]
    if inputs.get("offloaded"):
        inputs = api("GET", f"/runs/{run_id}/payloads/inputs")
        inputs = inputs.get("value", inputs)
    else:
        inputs = inputs["value"]
    data = inputs["data"]
    assert data["unicode"] == payload["unicode"] and data["big"] == payload["big"]
    assert data["number"] == payload["number"] and data["float"] == payload["float"]
    assert data["nul"] in ("a\u0000b", "ab", "a\\u0000b"), repr(data["nul"])
    depth, node = 0, data["nested"]
    while isinstance(node, dict):
        node, depth = node["n"], depth + 1
    assert depth == 200 and node == "leaf", depth


@check("c10-attachments")
def attachments() -> None:
    try:
        from langsmith.schemas import Attachment
    except ImportError as error:
        raise Unsupported("langsmith.schemas.Attachment") from error
    run_client = client()
    project = project_name("c10")
    run_id = uuid.uuid4()
    data = bytes(range(256)) * 64

    # An explicit parameter: versions before 0.4 take attachments only from those.
    def attached(blob: Any) -> str:
        return "ok"

    attached.__annotations__ = {"blob": Attachment, "return": str}
    wrapped = (
        traceable(name="attached", dangerously_allow_filesystem=False)(attached)
        if "dangerously_allow_filesystem" in inspect.signature(traceable).parameters
        else traceable(name="attached")(attached)
    )
    traced(
        run_client,
        project,
        wrapped,
        run_id=run_id,
        blob=Attachment(mime_type="application/octet-stream", data=data),
    )
    run_client.flush()
    detail = wait(
        "the attachment", lambda: (d := run_detail(run_id)) and d.get("attachments") and d
    )
    names = [a["name"] if isinstance(a, dict) else a for a in detail["attachments"]]
    assert names == ["blob"], names
    with urllib.request.urlopen(
        f"{ENDPOINT}/api/v1/runs/{run_id}/attachments/blob", timeout=30
    ) as response:
        assert response.read() == data


@check("c11-batch-retry-is-idempotent")
def retried_batch() -> None:
    run_client = client(auto_batch_tracing=False)
    project = project_name("c11")
    run_id = uuid.uuid4()
    run = {
        "id": str(run_id),
        "name": "batched",
        "run_type": "chain",
        "inputs": {"i": 1},
        "session_name": project,
        "trace_id": str(run_id),
        "start_time": datetime.datetime.now(datetime.timezone.utc).isoformat(),
    }
    if not hasattr(run_client, "batch_ingest_runs"):
        raise Unsupported("Client.batch_ingest_runs")
    stamp = datetime.datetime.now(datetime.timezone.utc)
    run["dotted_order"] = stamp.strftime("%Y%m%dT%H%M%S%fZ") + str(run_id)
    run_client.batch_ingest_runs(create=[run])
    run_client.batch_ingest_runs(create=[run])  # a client retry of the same create
    detail = wait("the batched run", lambda: run_detail(run_id))
    assert detail["name"] == "batched" and value(detail, "inputs") == {"i": 1}


@check("c12-feedback")
def feedback() -> None:
    run_client = client()
    project = project_name("c12")
    run_id = uuid.uuid4()

    @traceable(name="scored")
    def scored() -> int:
        return 1

    traced(run_client, project, scored, run_id=run_id)
    if hasattr(run_client, "flush"):
        run_client.flush()
    wait("the scored run", lambda: run_detail(run_id))
    created = run_client.create_feedback(run_id, key="correctness", score=0.5, comment="ok")
    read = wait("the feedback", lambda: run_client.read_feedback(created.id))
    assert read.key == "correctness" and read.score == 0.5
    run_client.update_feedback(created.id, score=1.0)
    listed = wait(
        "the updated feedback",
        lambda: [f for f in run_client.list_feedback(run_ids=[run_id]) if f.score == 1.0],
    )
    assert len(listed) == 1
    served = api("GET", f"/feedback?run_id={run_id}")
    assert [f["key"] for f in served["items"]] == ["correctness"], served
    run_client.delete_feedback(created.id)
    wait("the deletion", lambda: not api("GET", f"/feedback?run_id={run_id}")["items"])


@check("c06-evaluate-with-a-code-evaluator")
def evaluate() -> None:
    run_client = client()
    dataset = run_client.create_dataset(project_name("c06"))
    if "inputs" in inspect.signature(run_client.create_examples).parameters:
        run_client.create_examples(
            inputs=[{"q": "q1"}, {"q": "q2"}],
            outputs=[{"a": "a1"}, {"a": "a2"}],
            dataset_id=dataset.id,
        )
    else:
        run_client.create_examples(
            dataset_id=dataset.id,
            examples=[
                {"inputs": {"q": "q1"}, "outputs": {"a": "a1"}},
                {"inputs": {"q": "q2"}, "outputs": {"a": "a2"}},
            ],
        )

    def target(inputs: dict[str, Any]) -> dict[str, Any]:
        return {"a": inputs["q"].replace("q", "a")}

    def exact(run: Any, example: Any) -> dict[str, Any]:
        return {"key": "exact", "score": int(run.outputs["a"] == example.outputs["a"])}

    if hasattr(run_client, "evaluate"):
        results = run_client.evaluate(
            target, data=dataset.name, evaluators=[exact], max_concurrency=0
        )
    else:
        try:
            from langsmith.evaluation import evaluate as legacy
        except ImportError as error:
            raise Unsupported("evaluate") from error
        results = legacy(
            target, data=dataset.name, evaluators=[exact], client=run_client, max_concurrency=0
        )
    run_client.flush() if hasattr(run_client, "flush") else None
    name = results.experiment_name
    experiment = wait(
        "the experiment", lambda: [p for p in api("GET", "/projects")["items"] if p["name"] == name]
    )
    runs = wait(
        "the target runs",
        lambda: (
            (
                r := api(
                    "POST",
                    "/runs/query",
                    {
                        "project_ids": [experiment[0]["id"]],
                        "is_root": True,
                        "limit": 50,
                        "time_range": {
                            "from": "2000-01-01T00:00:00Z",
                            "to": "2100-01-01T00:00:00Z",
                        },
                    },
                )["items"]
            )
            and len(r) == 2
            and r
        ),
    )
    for run in runs:
        scores = wait(
            "the exact feedback",
            lambda run=run: [
                f["score"]
                for f in api("GET", f"/feedback?run_id={run['id']}")["items"]
                if f["key"] == "exact"
            ],
        )
        assert scores == [1], scores


def main() -> int:
    global ENDPOINT
    parser = argparse.ArgumentParser()
    parser.add_argument("--endpoint", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--only", nargs="*")
    args = parser.parse_args()
    ENDPOINT = args.endpoint.rstrip("/")
    for name in sorted(CHECKS):
        if args.only and name not in args.only:
            continue
        started = time.monotonic()
        try:
            CHECKS[name]()
            outcome: dict[str, Any] = {"status": "passed"}
        except Unsupported as missing:
            outcome = {"status": "unsupported", "missing": str(missing)}
        except Exception as error:
            outcome = {
                "status": "failed",
                "error": f"{type(error).__name__}: {error}"[:600],
                "where": traceback.format_exc().splitlines()[-3:],
            }
        outcome["seconds"] = round(time.monotonic() - started, 3)
        RESULTS[name] = outcome
    report = {
        "sdk": "langsmith",
        "version": langsmith.__version__,
        "python": sys.version.split()[0],
        "checks": RESULTS,
    }
    with open(args.out, "w") as handle:
        json.dump(report, handle, indent=2, sort_keys=True)
    return 0 if all(r["status"] != "failed" for r in RESULTS.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
