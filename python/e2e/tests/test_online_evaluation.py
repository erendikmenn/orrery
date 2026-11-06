"""Online and offline evaluation end to end (docs/architecture.md
sections 5.4 and 10, ADR 0016; contract test 6, orrery side).

Rules on projects traced by the langsmith SDK, and on the dataset of an
SDK ``evaluate()`` experiment, enqueue ``evaluate_run`` jobs that the
worker ``orrery --role all`` supervises runs: an LLM judge through the
LLM proxy with a selected LLM provider credential (tiny prompts; skipped without
a usable provider key) and a code evaluator in its sandbox. Their
feedback points at a readable evaluator run in the ``evaluators``
project, with the judge's call, its tokens and its cost. Sampling with a
rate below 1 picks exactly the runs the documented hash picks, a backfill
evaluates runs from before the rule, and a worker killed in the middle of
a job leaves it to the reaper: the job runs again and its feedback is
written once.

Everything lives in the authenticated process's workspace, created for
this run (``scripts/e2e.sh`` shreds its data keys at the end).
"""

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import signal
import tempfile
import time
import uuid
from collections.abc import Callable
from typing import Any

import langsmith
import pytest
from langsmith import evaluate, traceable, tracing_context

from orrery_e2e import api, llm_model, providers

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
    pytest.mark.filterwarnings("ignore::UserWarning"),
]

#: The namespace of the feedback ids and evaluator runs of jobs
#: (docs/contracts/data-model.md section 3.2).
JOB_OUTPUT_NAMESPACE = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")

JUDGE_SCHEMA = {
    "type": "object",
    "properties": {
        "reasoning": {"type": "string", "description": "One short sentence."},
        "correct": {"type": "boolean"},
    },
}


def _client(endpoint: str, key: str) -> langsmith.Client:
    return langsmith.Client(api_url=f"{endpoint}/langsmith", api_key=key)


def _wait(what: str, check: Callable[[], Any], timeout: float = 120.0) -> Any:
    """``check()`` once it returns something truthy."""
    deadline = time.monotonic() + timeout
    while True:
        value = check()
        if value:
            return value
        assert time.monotonic() < deadline, f"timed out waiting for {what}"
        time.sleep(0.5)


def _credential(endpoint: str, key: str) -> str:
    """A credential holding the selected LLM provider key, read from the environment
    here, so that no test frame holds it (a failing test's traceback
    shows its arguments)."""
    credential = api.post(
        endpoint,
        "/provider-credentials",
        {
            "name": f"e2e-judge-{uuid.uuid4().hex[:8]}",
            "base_url": providers.base_url(),
            "api_key": os.environ[providers.key_env()],
            "default_model": llm_model(),
        },
        key=key,
    )
    return str(credential["id"])


def _judge(endpoint: str, key: str, credential: str, content: str) -> dict[str, Any]:
    return dict(
        api.post(
            endpoint,
            "/evaluators",
            {
                "name": f"judge-{uuid.uuid4().hex[:8]}",
                "kind": "llm_judge",
                "config": {
                    "messages": [
                        {"role": "system", "content": "You grade answers. Be brief."},
                        {"role": "user", "content": content},
                    ],
                    "output_schema": JUDGE_SCHEMA,
                    "comment_field": "reasoning",
                    "model": llm_model(),
                    "temperature": 0,
                    "max_tokens": 120,
                },
                "provider_credential_id": credential,
            },
            key=key,
        )
    )


def _code(endpoint: str, key: str, source: str, keys: list[str], timeout: int = 30) -> str:
    created = api.post(
        endpoint,
        "/evaluators",
        {
            "name": f"code-{uuid.uuid4().hex[:8]}",
            "kind": "code",
            "feedback_keys": keys,
            "config": {"source": source, "timeout_seconds": timeout},
        },
        key=key,
    )
    return str(created["id"])


def _project(endpoint: str, key: str, prefix: str) -> dict[str, Any]:
    name = f"{prefix}-{uuid.uuid4().hex[:8]}"
    return dict(api.post(endpoint, "/projects", {"name": name}, key=key))


def _rule(endpoint: str, key: str, evaluator: str, **target: Any) -> dict[str, Any]:
    body = {"name": f"rule-{uuid.uuid4().hex[:8]}", "evaluator_id": evaluator, "grace_seconds": 1}
    return dict(api.post(endpoint, "/evaluator-rules", {**body, **target}, key=key))


def _trace(client: langsmith.Client, project: str, answers: dict[str, str]) -> list[uuid.UUID]:
    """One root run per question, answered without a model."""

    @traceable(name="answer")
    def answer(question: str) -> dict[str, str]:
        return {"answer": answers[question]}

    ids = []
    with tracing_context(enabled=True, client=client, project_name=project):
        for question in answers:
            run_id = uuid.uuid4()
            answer(question, langsmith_extra={"run_id": run_id})
            ids.append(run_id)
    client.flush()
    return ids


def _feedback(endpoint: str, key: str, run_id: uuid.UUID, feedback_key: str) -> list[Any]:
    page = api.get(endpoint, "/feedback", key=key, run_id=str(run_id))
    return [f for f in page["items"] if f["key"] == feedback_key]


def _jobs(endpoint: str, key: str, rule: str) -> list[Any]:
    return list(api.get(endpoint, "/jobs", key=key, rule_id=rule, limit="200")["items"])


def _sampled(rule: str, run: uuid.UUID, rate: float) -> bool:
    """The rule scheduler's sampling (data-model section 11)."""
    digest = hashlib.sha256(b"orrery/rule-sample/v1" + uuid.UUID(rule).bytes + run.bytes).digest()
    return int.from_bytes(digest[:8], "big") / 2**64 < rate


def _evaluator_run(endpoint: str, key: str, feedback: dict[str, Any]) -> dict[str, Any]:
    """The evaluator run a feedback entry came from, checked: a chain run
    in the ``evaluators`` project whose trace holds the judge's call."""
    source = feedback["source_run_id"]
    assert source is not None
    # Feedback validation precedes the final trace. A visible feedback entry
    # is not a completion barrier for the rest of the job's writes.
    _wait(
        "the evaluator job's terminal outcome",
        lambda: (
            api.get(endpoint, f"/jobs/{feedback['extra']['job_id']}", key=key)["status"]
            in {"succeeded", "failed"}
        ),
    )
    run = api.get(endpoint, f"/runs/{source}", key=key)
    assert run["run_type"] == "chain"
    project = api.get(endpoint, f"/projects/{run['project_id']}", key=key)
    assert project["name"] == "evaluators"
    return dict(run)


@pytest.mark.usefixtures("llm_provider")
def test_an_online_judge_scores_traced_runs_through_the_proxy(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    credential = _credential(endpoint, key)
    judge = _judge(
        endpoint,
        key,
        credential,
        "Question: {{inputs.question}}\nAnswer: {{outputs.answer}}\nIs the answer correct?",
    )
    try:
        project = _project(endpoint, key, "e2e-online")
        rule = _rule(endpoint, key, judge["id"], target_kind="project", project_id=project["id"])
        client = _client(endpoint, key)
        runs = _trace(client, project["name"], {"What is 2+2?": "4", "What is 3+3?": "7"})

        entries = {
            run: _wait(
                f"the judge's feedback on {run}",
                lambda run=run: _feedback(endpoint, key, run, "correct"),
            )
            for run in runs
        }
        assert [entries[run][0]["score"] for run in runs] == [True, False]
        for run in runs:
            [entry] = entries[run]
            assert entry["source_type"] == "model"
            assert entry["is_error"] is False
            assert entry["comment"]
            assert entry["extra"]["evaluator"]["id"] == judge["id"]
            evaluator_run = _evaluator_run(endpoint, key, entry)
            assert evaluator_run["name"] == judge["name"]
            tree = api.get(endpoint, f"/traces/{evaluator_run['trace_id']}", key=key)
            calls = [r for r in tree["runs"] if r["run_type"] == "llm"]
            assert len(calls) >= 1
            call = calls[-1]
            assert call["total_tokens"] > 0
            # Unpriced provider/model aliases have null cost by contract.
            if call["total_cost"] is not None:
                assert float(call["total_cost"]) >= 0
            assert call["model"] == llm_model()
        jobs = _jobs(endpoint, key, rule["id"])
        assert len(jobs) == 2
        for job in jobs:
            assert job["status"] == "succeeded", job["last_error"]
            assert job["usage"]["llm_calls"] >= 1
            assert (
                job["result"]["evaluator_run_id"]
                == entries[uuid.UUID(job["payload"]["run"]["id"])][0]["source_run_id"]
            )
        stats = api.get(endpoint, f"/evaluator-rules/{rule['id']}/stats", key=key)
        assert stats["jobs"]["succeeded"] == 2
        assert stats["jobs_enqueued"] == 2
        assert stats["last_tick_at"] is not None

        # The dry run scores without writing feedback.
        tested = api.post(
            endpoint,
            "/evaluators/test",
            {"evaluator_id": judge["id"], "run_id": str(runs[0]), "wait_seconds": 60},
            key=key,
        )
        assert tested["status"] == "succeeded", tested["last_error"]
        [preview] = tested["result"]["feedback"]
        assert preview["key"] == "correct"
        assert preview["score"] is True
        assert len(_feedback(endpoint, key, runs[0], "correct")) == 1
        api.delete(endpoint, f"/evaluator-rules/{rule['id']}", key=key)
    finally:
        api.delete(endpoint, f"/evaluators/{judge['id']}", key=key)
        api.delete(endpoint, f"/provider-credentials/{credential}", key=key)


@pytest.mark.usefixtures("llm_provider")
def test_a_dataset_rule_scores_an_sdk_experiment(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    credential = _credential(endpoint, key)
    cleanup: list[str] = []
    try:
        dataset = client.create_dataset(f"e2e-rule-dataset-{uuid.uuid4().hex[:8]}")
        client.create_examples(
            dataset_id=dataset.id,
            examples=[
                {"inputs": {"question": "What is 2+2?"}, "outputs": {"answer": "4"}},
                {"inputs": {"question": "What is 5+5?"}, "outputs": {"answer": "10"}},
            ],
        )
        judge = _judge(
            endpoint,
            key,
            credential,
            "Question: {{inputs.question}}\nReference: {{reference_outputs.answer}}\n"
            "Answer: {{outputs.answer}}\nDoes the answer match the reference?",
        )
        cleanup.append(f"/evaluators/{judge['id']}")
        rule = _rule(endpoint, key, judge["id"], target_kind="dataset", dataset_id=str(dataset.id))

        answers = {"What is 2+2?": "4", "What is 5+5?": "11"}
        results = evaluate(
            lambda inputs: {"answer": answers[inputs["question"]]},
            data=dataset.name,
            client=client,
            experiment_prefix="e2e-orrery-judge",
        )
        experiment = results.experiment_name
        client.flush()
        project = client.read_project(project_name=experiment)
        roots = list(client.list_runs(project_id=project.id, is_root=True))
        assert len(roots) == 2
        by_answer = {}
        for root in roots:
            [entry] = _wait(
                f"the dataset rule's feedback on {root.id}",
                lambda root=root: _feedback(endpoint, key, root.id, "correct"),
            )
            by_answer[root.outputs["answer"]] = entry
            evaluator_run = _evaluator_run(endpoint, key, entry)
            detail = api.get(endpoint, f"/runs/{evaluator_run['id']}", key=key)
            metadata = detail["extra"]["value"]["metadata"]
            assert metadata["reference_example_id"] == str(root.reference_example_id)
        assert by_answer["4"]["score"] is True
        assert by_answer["11"]["score"] is False
        # The SDK sees the judge's run as the feedback's source.
        sdk = list(client.list_feedback(run_ids=[roots[0].id], feedback_key=["correct"]))
        assert sdk
        assert sdk[0].feedback_source is not None
        # And the comparison shows it per example.
        compared = api.post(
            endpoint, "/experiments/compare", {"experiment_ids": [str(project.id)]}, key=key
        )
        scores = [
            run["feedback"]["correct"][0]["score"]
            for row in compared["rows"]
            for run in row["results"][str(project.id)]
        ]
        assert sorted(scores) == [False, True]
        jobs = _jobs(endpoint, key, rule["id"])
        assert {job["priority"] for job in jobs} == {"experiment"}
        assert {job["experiment_id"] for job in jobs} == {str(project.id)}
    finally:
        for path in cleanup:
            api.delete(endpoint, path, key=key)
        api.delete(endpoint, f"/provider-credentials/{credential}", key=key)


LENGTH = """
def evaluate(run, example):
    return {"key": "length", "score": len(run["outputs"]["answer"])}
"""


def test_a_code_rule_samples_by_hash_and_backfills_the_past(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    project = _project(endpoint, key, "e2e-code")
    past = _trace(client, project["name"], {f"past {i}": "x" * i for i in range(1, 9)})
    evaluator = _code(endpoint, key, LENGTH, ["length"])
    rule = _rule(
        endpoint,
        key,
        evaluator,
        target_kind="project",
        project_id=project["id"],
        sampling_rate=0.5,
    )
    fresh = _trace(client, project["name"], {f"new {i}": "y" * i for i in range(1, 25)})
    picked = {run for run in fresh if _sampled(rule["id"], run, 0.5)}
    assert 0 < len(picked) < len(fresh)

    def evaluated() -> set[uuid.UUID]:
        return {
            uuid.UUID(job["payload"]["run"]["id"])
            for job in _jobs(endpoint, key, rule["id"])
            if job["status"] == "succeeded"
        }

    _wait("the sampled runs' jobs", lambda: evaluated() >= picked)
    time.sleep(3)  # a few more ticks: nothing else is picked
    assert evaluated() == picked
    run = next(iter(picked))
    [entry] = _feedback(endpoint, key, run, "length")
    answer = api.get(endpoint, f"/runs/{run}", key=key)["outputs"]["value"]["answer"]
    assert entry["score"] == len(answer)
    assert _evaluator_run(endpoint, key, entry)["status"] == "success"

    # A backfill over the past hour adds the sampled runs from before the
    # rule, at backfill priority, and nothing twice.
    api.post(
        endpoint,
        f"/evaluator-rules/{rule['id']}/backfill",
        {"start_time": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 3600))},
        key=key,
    )
    old = {run for run in past if _sampled(rule["id"], run, 0.5)}
    _wait("the backfill's jobs", lambda: evaluated() >= picked | old)
    stats = _wait(
        "the backfill to finish",
        lambda: (
            s
            if (s := api.get(endpoint, f"/evaluator-rules/{rule['id']}/stats", key=key))[
                "backfill"
            ]["status"]
            == "done"
            else None
        ),
    )
    assert stats["jobs"]["succeeded"] == len(picked | old)
    priorities = {
        uuid.UUID(job["payload"]["run"]["id"]): job["priority"]
        for job in _jobs(endpoint, key, rule["id"])
    }
    assert all(priorities[run] == "backfill" for run in old)
    api.delete(endpoint, f"/evaluators/{evaluator}", key=key)


SLOW_ONCE = """
import os, time

def evaluate(run, example):
    marker = run["inputs"]["marker"]
    if not os.path.exists(marker):
        with open(marker, "w") as out:
            out.write(str(os.getppid()))
        time.sleep(40)
    return {"key": "survived", "score": 1}
"""


def test_a_worker_killed_mid_job_is_requeued_and_its_feedback_written_once(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    project = _project(endpoint, key, "e2e-killed")
    evaluator = _code(endpoint, key, SLOW_ONCE, ["survived"], timeout=60)
    rule = _rule(endpoint, key, evaluator, target_kind="project", project_id=project["id"])
    with tempfile.TemporaryDirectory() as tmp:
        marker = pathlib.Path(tmp) / "worker.pid"

        @traceable(name="slow")
        def slow(marker: str) -> dict[str, str]:
            return {"answer": "ok"}

        run = uuid.uuid4()
        with tracing_context(enabled=True, client=client, project_name=project["name"]):
            slow(str(marker), langsmith_extra={"run_id": run})
        client.flush()
        _wait("the first attempt to start", marker.exists, timeout=90)
        time.sleep(0.5)
        worker = int(marker.read_text())
        # The supervised worker's whole process group, as a crash would
        # end it; orrery restarts it.
        os.killpg(os.getpgid(worker), signal.SIGKILL)

        job = _wait(
            "the job to finish after the reaper requeued it",
            lambda: next(
                (j for j in _jobs(endpoint, key, rule["id"]) if j["status"] == "succeeded"),
                None,
            ),
            timeout=120,
        )
    assert job["attempts"] == 2
    entries = _feedback(endpoint, key, run, "survived")
    assert len(entries) == 1
    expected = uuid.uuid5(JOB_OUTPUT_NAMESPACE, f"{job['idempotency_key']}/survived")
    assert entries[0]["id"] == str(expected)
    assert entries[0]["source_run_id"] == job["result"]["evaluator_run_id"]
    api.delete(endpoint, f"/evaluators/{evaluator}", key=key)


@pytest.mark.parametrize("keys", [["recovered"], ["recovered", "absent"]])
def test_manual_evaluator_retry_replaces_the_logical_outcome(
    auth_orrery: tuple[str, str, str],
    keys: list[str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    project = _project(endpoint, key, "retry-outcome")
    evaluator = _code(
        endpoint,
        key,
        "def evaluate(run, example):\n"
        "    if run['outputs']['answer'] == 'fail':\n"
        "        raise ValueError('attempt failed')\n"
        "    return {'key': 'recovered', 'score': 1}\n",
        keys,
    )
    rule = _rule(endpoint, key, evaluator, target_kind="project", project_id=project["id"])
    [target] = _trace(client, project["name"], {"retry": "fail"})
    failed = _wait(
        "the failed evaluator job",
        lambda: next(
            (j for j in _jobs(endpoint, key, rule["id"]) if j["status"] == "failed"), None
        ),
    )
    root_id = failed["payload"]["evaluator_run_id"]
    first = api.get(endpoint, f"/runs/{root_id}", key=key)
    assert first["outputs"]["value"]["outcome"] == "error"
    client.update_run(target, outputs={"answer": "ok"})
    client.flush()
    _wait(
        "the updated target",
        lambda: api.get(endpoint, f"/runs/{target}", key=key)["outputs"]["value"]["answer"] == "ok",
    )
    api.post(endpoint, f"/jobs/{failed['id']}/retry", {}, key=key)
    _wait(
        "the successful retry",
        lambda: api.get(endpoint, f"/jobs/{failed['id']}", key=key)["status"] == "succeeded",
    )
    root = api.get(endpoint, f"/runs/{root_id}", key=key)
    assert root["status"] == "success"
    assert root["outputs"]["value"]["outcome"] == "success"
    assert "error" not in root["outputs"]["value"]
    [feedback] = _feedback(endpoint, key, target, "recovered")
    assert feedback["score"] == 1
    assert not feedback["is_error"]
    assert _feedback(endpoint, key, target, "absent") == []
    api.delete(endpoint, f"/evaluators/{evaluator}", key=key)


def test_rejected_feedback_replaces_every_partial_result(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    project = _project(endpoint, key, "partial-feedback")
    suffix = uuid.uuid4().hex[:8]
    keys = [f"partial_{part}_{suffix}" for part in ("a", "b", "unwritten")]
    for feedback_key in keys:
        api.put(
            endpoint,
            f"/feedback-configs/{feedback_key}",
            {"config": {"type": "continuous", "min": 0, "max": 1}},
            key=key,
        )
    evaluator = _code(
        endpoint,
        key,
        "def evaluate(run, example):\n"
        f"    return {{'results': [{{'key': {keys[0]!r}, 'score': 1}}, "
        f"{{'key': {keys[1]!r}, 'score': 2}}]}}\n",
        keys,
    )
    rule = _rule(endpoint, key, evaluator, target_kind="project", project_id=project["id"])
    [target] = _trace(client, project["name"], {"partial": "ok"})
    failed = _wait(
        "the feedback rejection to fail the job",
        lambda: next(
            (j for j in _jobs(endpoint, key, rule["id"]) if j["status"] == "failed"), None
        ),
    )
    assert failed["attempts"] == 1
    for feedback_key in keys:
        [entry] = _feedback(endpoint, key, target, feedback_key)
        assert entry["is_error"]
        assert entry["score"] is None
        assert entry["value"] is None
    root = api.get(endpoint, f"/runs/{failed['payload']['evaluator_run_id']}", key=key)
    assert root["outputs"]["value"]["outcome"] == "error"
    api.delete(endpoint, f"/evaluators/{evaluator}", key=key)
    client.close()


def test_unicode_dry_run_completes_with_bounded_preview_bytes(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = _client(endpoint, key)
    project = _project(endpoint, key, "unicode-preview")
    [target] = _trace(client, project["name"], {"unicode": "ok"})
    keys = [f"unicode_{index}" for index in range(20)]
    evaluator = _code(
        endpoint,
        key,
        "def evaluate(run, example):\n"
        f"    return {{'results': [{{'key': k, 'score': 1, 'value': '😀' * 1500, "
        f"'comment': '😀' * 1500}} for k in {keys!r}]}}\n",
        keys,
    )
    try:
        tested = api.post(
            endpoint,
            "/evaluators/test",
            {"evaluator_id": evaluator, "run_id": str(target), "wait_seconds": 60},
            key=key,
        )
        assert tested["status"] == "succeeded", tested["last_error"]
        assert tested["attempts"] == 1
        assert [item["key"] for item in tested["result"]["feedback"]] == keys
        assert len(json.dumps(tested["result"]).encode("utf-8")) <= 65_536
        assert all(item["score"] == 1 for item in tested["result"]["feedback"])
        assert _feedback(endpoint, key, target, keys[0]) == []
    finally:
        api.delete(endpoint, f"/evaluators/{evaluator}", key=key)
        client.close()
