"""Named evaluation scenarios that run on the real worker without a model.

RL-03, RL-08 and EX-05 need `orrery --role all` with its supervised worker, and
the SDK for the last one. A code evaluator and a template that fails before any
provider call keep them independent of the provider chain.
"""

from __future__ import annotations

import time
import uuid
from collections.abc import Callable
from typing import Any

import langsmith
import pytest
from langsmith import evaluate, traceable, tracing_context

from orrery_e2e import api

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
    pytest.mark.filterwarnings("ignore::UserWarning"),
]

SCORE = 'def evaluate(run, example):\n    return {"key": "seen", "score": 1}\n'


def wait(what: str, check: Callable[[], Any], timeout: float = 60.0) -> Any:
    deadline = time.monotonic() + timeout
    while True:
        value = check()
        if value:
            return value
        assert time.monotonic() < deadline, f"timed out waiting for {what}"
        time.sleep(0.5)


def code_evaluator(endpoint: str, key: str) -> str:
    created = api.post(
        endpoint,
        "/evaluators",
        {
            "name": f"code-{uuid.uuid4().hex[:8]}",
            "kind": "code",
            "feedback_keys": ["seen"],
            "config": {"source": SCORE, "timeout_seconds": 30},
        },
        key=key,
    )
    return str(created["id"])


def rule_on(endpoint: str, key: str, evaluator: str, project: str) -> str:
    created = api.post(
        endpoint,
        "/evaluator-rules",
        {
            "name": f"rule-{uuid.uuid4().hex[:8]}",
            "evaluator_id": evaluator,
            "target_kind": "project",
            "project_id": project,
            "grace_seconds": 1,
        },
        key=key,
    )
    return str(created["id"])


def jobs_of(endpoint: str, key: str, rule: str) -> list[dict[str, Any]]:
    return list(api.get(endpoint, "/jobs", key=key, rule_id=rule, limit="200")["items"])


def trace_one(client: langsmith.Client, project: str) -> uuid.UUID:
    @traceable(name="scenario")
    def answer(question: str) -> dict[str, str]:
        return {"answer": question}

    run_id = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        answer("q", langsmith_extra={"run_id": run_id})
    client.flush()
    return run_id


def client_of(endpoint: str, key: str) -> langsmith.Client:
    return langsmith.Client(api_url=f"{endpoint}/langsmith", api_key=key)


def evaluators_project(endpoint: str, key: str) -> dict[str, Any]:
    listed = api.get(endpoint, "/projects", key=key, name_contains="evaluators")["items"]
    [project] = [item for item in listed if item["name"] == "evaluators"]
    return dict(project)


def test_rl03_a_rule_on_evaluators_skips_runs_written_by_a_job(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = client_of(endpoint, key)
    project = api.post(endpoint, "/projects", {"name": f"rl03-{uuid.uuid4().hex[:8]}"}, key=key)
    first = rule_on(endpoint, key, code_evaluator(endpoint, key), project["id"])
    target = trace_one(client, project["name"])
    wait(
        "the first rule's job",
        lambda: any(job["status"] == "succeeded" for job in jobs_of(endpoint, key, first)),
    )
    evaluators = evaluators_project(endpoint, key)
    evaluator = code_evaluator(endpoint, key)
    second = rule_on(endpoint, key, evaluator, evaluators["id"])
    api.post(
        endpoint,
        f"/evaluator-rules/{second}/backfill",
        {"start_time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 3600))},
        key=key,
    )
    # A run nobody's job wrote is evaluated: the rule is alive, and it is the
    # job-written runs it skips.
    plain = trace_one(client, "evaluators")
    done = wait(
        "the rule to evaluate the plain run",
        lambda: [
            job
            for job in jobs_of(endpoint, key, second)
            if job["payload"]["run"]["id"] == str(plain)
        ],
    )
    assert done
    time.sleep(3)  # A few more scheduler ticks.
    evaluated = {job["payload"]["run"]["id"] for job in jobs_of(endpoint, key, second)}
    assert evaluated == {str(plain)}
    assert str(target) not in evaluated
    api.delete(endpoint, f"/evaluator-rules/{second}", key=key)
    api.delete(endpoint, f"/evaluator-rules/{first}", key=key)


def test_rl08_a_missing_template_path_is_error_feedback_on_every_key_and_no_retry(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = client_of(endpoint, key)
    project = api.post(endpoint, "/projects", {"name": f"rl08-{uuid.uuid4().hex[:8]}"}, key=key)
    credential = api.post(
        endpoint,
        "/provider-credentials",
        {
            "name": f"never-called-{uuid.uuid4().hex[:8]}",
            "base_url": "https://provider.invalid/v1",
            "api_key": "fake-never-called",
            "default_model": "fake",
        },
        key=key,
    )
    judge = api.post(
        endpoint,
        "/evaluators",
        {
            "name": f"judge-{uuid.uuid4().hex[:8]}",
            "kind": "llm_judge",
            "provider_credential_id": credential["id"],
            "config": {
                "model": "fake",
                "messages": [{"role": "user", "content": "{{inputs.absent}}"}],
                "output_schema": {
                    "type": "object",
                    "properties": {"first": {"type": "boolean"}, "second": {"type": "boolean"}},
                },
            },
        },
        key=key,
    )
    rule = rule_on(endpoint, key, judge["id"], project["id"])
    run = trace_one(client, project["name"])
    [job] = wait(
        "the job to end",
        lambda: [j for j in jobs_of(endpoint, key, rule) if j["status"] == "failed"],
    )
    assert job["attempts"] == 1
    assert "no value" in str(job.get("last_error", ""))
    entries = api.get(endpoint, "/feedback", key=key, run_id=str(run))["items"]
    by_key = {entry["key"]: entry for entry in entries}
    assert set(by_key) == {"first", "second"}
    for entry in by_key.values():
        assert entry["extra"]["error"] is True
        assert "no value" in entry["comment"]
        assert entry.get("score") is None
    api.delete(endpoint, f"/evaluator-rules/{rule}", key=key)


def test_ex05_an_sdk_evaluator_that_raises_is_counted_in_errors(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = client_of(endpoint, key)
    dataset = client.create_dataset(f"ex05-{uuid.uuid4().hex[:8]}")
    client.create_examples(dataset_id=dataset.id, examples=[{"inputs": {"q": "a"}}])

    def target(inputs: dict[str, Any]) -> dict[str, Any]:
        return {"answer": inputs["q"]}

    def raising(outputs: dict[str, Any]) -> dict[str, Any]:
        raise ValueError("evaluator failed on purpose")

    results = evaluate(target, data=dataset.name, evaluators=[raising], client=client)
    results.wait()
    client.flush()
    experiment = wait(
        "the experiment's error count",
        lambda: next(
            (
                item
                for item in api.get(endpoint, "/experiments", key=key, dataset_id=str(dataset.id))[
                    "items"
                ]
                if item["aggregates"]["feedback_stats"].get("raising", {}).get("errors")
            ),
            None,
        ),
        timeout=30,
    )
    assert experiment["aggregates"]["feedback_stats"]["raising"]["errors"] == 1
