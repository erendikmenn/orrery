"""Experiments through the langsmith SDK's ``evaluate()`` and
``aevaluate()`` (docs/contracts/langsmith-compat.md section 8, contract
test 6): the experiment project and its final PATCH, root runs that
reference the examples (with repetitions), the ``evaluators`` project and
feedback pointing at its runs, summary feedback, ``evaluate()`` on the
existing experiment, the reads ``get_test_results`` makes, and the same
experiments read back through orrery's ``/api/v1/experiments`` and
``/api/v1/experiments/compare``.

The target and the LLM judge call the selected LLM provider with a few tokens each; those
tests skip without a usable provider key. The orrery-side judge of
contract test 6 (a dataset rule scoring an ``evaluate()`` experiment) is
in ``test_online_evaluation.py``.
"""

from __future__ import annotations

import asyncio
import collections
import os
import types
import uuid
from typing import Any

import pytest
from langsmith import Client, aevaluate, evaluate
from langsmith import schemas as ls_schemas
from langsmith.evaluation import _runner
from langsmith.wrappers import wrap_openai
from openai import AsyncOpenAI, OpenAI

from orrery_e2e import api, llm_model, providers
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
    pytest.mark.filterwarnings("ignore::UserWarning"),
]

#: The dataset: questions with one-word reference answers.
QUESTIONS = [
    ("What is 2+2? Reply with the number only.", "4"),
    ("What is 3+3? Reply with the number only.", "6"),
]
REPETITIONS = 2


def _dataset(client: Client, prefix: str) -> ls_schemas.Dataset:
    dataset = client.create_dataset(ls.unique_project(prefix))
    client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {"inputs": {"question": question}, "outputs": {"answer": answer}}
            for question, answer in QUESTIONS
        ],
    )
    return dataset


def _ask(content: str, max_tokens: int) -> dict[str, Any]:
    return {
        "model": llm_model(),
        "messages": [{"role": "user", "content": content}],
        "max_tokens": max_tokens,
        "temperature": 0,
    }


def _judge_prompt(inputs: dict, outputs: dict, reference_outputs: dict) -> str:
    return (
        f"Question: {inputs['question']}\nReference answer: {reference_outputs['answer']}\n"
        f"Given answer: {outputs['answer']}\nIs the given answer correct? Reply yes or no."
    )


def exact(outputs: dict, reference_outputs: dict) -> bool:
    """A code evaluator: the answer starts with the reference."""
    return str(outputs["answer"]).strip().startswith(reference_outputs["answer"])


def accuracy(outputs: list[dict], reference_outputs: list[dict]) -> dict:
    """A summary evaluator over the whole experiment."""
    hits = sum(
        str(o["answer"]).strip().startswith(r["answer"])
        for o, r in zip(outputs, reference_outputs, strict=True)
    )
    return {"key": "accuracy", "score": hits / len(outputs)}


def short(outputs: dict) -> bool:
    """The evaluator added later, on the existing experiment."""
    return len(str(outputs["answer"])) <= 20


def _check_experiment(
    client: Client,
    endpoint: str,
    experiment_name: str,
    dataset: ls_schemas.Dataset,
    judge_key: str,
) -> tuple[ls_schemas.TracerSession, list[ls_schemas.Run]]:
    """What every experiment of this module must hold, read back through
    the SDK: its project, its root runs and their feedback."""
    project = client.read_project(project_name=experiment_name)
    assert project.reference_dataset_id == dataset.id
    # The final PATCH: the dataset version, with orrery's progress hints
    # kept and the end recorded.
    assert project.metadata["dataset_version"]
    assert project.extra is not None
    progress = project.extra["__progress"]
    assert progress["num_repetitions"] == REPETITIONS
    assert progress["ended_at"]
    stored = api.project(endpoint, project.id)
    assert stored["kind"] == "experiment"
    assert stored["reference_dataset_version"] == 1

    examples = {e.id: e for e in client.list_examples(dataset_id=dataset.id)}
    roots = list(client.list_runs(project_id=project.id, is_root=True))
    assert len(roots) == len(QUESTIONS) * REPETITIONS
    per_example = collections.Counter(r.reference_example_id for r in roots)
    assert per_example == dict.fromkeys(examples, REPETITIONS)
    assert all(r.end_time is not None and r.error is None for r in roots)

    # Evaluator feedback on every root, from runs of the evaluators project.
    evaluators = client.read_project(project_name="evaluators")
    feedback = list(client.list_feedback(run_ids=[r.id for r in roots]))
    by_key = collections.Counter(f.key for f in feedback)
    assert by_key["exact"] == len(roots)
    assert by_key[judge_key] == len(roots)
    judged = [f for f in feedback if f.key == judge_key]
    for entry in judged:
        assert entry.feedback_source is not None
        assert entry.feedback_source.type == "model"
        source = entry.feedback_source.metadata["__run"]["run_id"]
        evaluator_run = client.read_run(source)
        assert evaluator_run.session_id == evaluators.id
        # The judge's own LLM call is traced under its evaluator run.
        children = list(client.list_runs(trace_id=evaluator_run.trace_id, run_type="llm"))
        assert children, "the judge's call is traced"
    return project, roots


def test_evaluate_runs_an_experiment_through_provider(
    orrery_endpoint: str, llm_provider: providers.Provider
) -> None:
    client = ls.client(orrery_endpoint)
    dataset = _dataset(client, "evaluate")
    openai = wrap_openai(
        OpenAI(base_url=providers.base_url(), api_key=os.environ[providers.key_env()])
    )

    def target(inputs: dict) -> dict:
        completion = openai.chat.completions.create(**_ask(inputs["question"], 5))
        return {"answer": (completion.choices[0].message.content or "").strip()}

    def judge(inputs: dict, outputs: dict, reference_outputs: dict) -> dict:
        prompt = _judge_prompt(inputs, outputs, reference_outputs)
        completion = openai.chat.completions.create(**_ask(prompt, 2))
        verdict = (completion.choices[0].message.content or "").strip().lower()
        return {"key": "judge", "score": verdict.startswith("y"), "comment": verdict}

    results = evaluate(
        target,
        data=dataset.name,
        evaluators=[exact, judge],
        summary_evaluators=[accuracy],
        experiment_prefix="e2e-evaluate",
        num_repetitions=REPETITIONS,
        max_concurrency=2,
        client=client,
    )
    client.flush()
    assert len(list(results)) == len(QUESTIONS) * REPETITIONS
    project, roots = _check_experiment(
        client, orrery_endpoint, results.experiment_name, dataset, "judge"
    )
    assert project.extra is not None
    assert set(project.extra["__progress"]["evaluator_keys"]) >= {"exact"}
    # The target's LLM call is a child of each root, with its tokens.
    llm = list(client.list_runs(project_id=project.id, run_type="llm"))
    assert len(llm) == len(roots)
    assert all((run.total_tokens or 0) > 0 for run in llm)

    # The summary evaluator's score is the experiment's own feedback.
    with_stats = client.read_project(project_id=project.id, include_stats=True)
    assert with_stats.session_feedback_stats is not None
    assert "accuracy" in with_stats.session_feedback_stats
    assert with_stats.feedback_stats is not None
    assert with_stats.feedback_stats["exact"]["n"] == len(roots)
    # list_projects(reference_dataset_id=...) finds it.
    listed = list(client.list_projects(reference_dataset_id=dataset.id))
    assert [p.id for p in listed] == [project.id]

    # evaluate() on the existing experiment: its roots through
    # /runs/query, its examples as of the dataset version, a new key.
    again = evaluate(results.experiment_name, evaluators=[short], client=client)
    client.flush()
    assert len(list(again)) == len(roots)
    added = list(client.list_feedback(run_ids=[r.id for r in roots], feedback_key=["short"]))
    assert len(added) == len(roots)
    assert {f.run_id for f in added} == {r.id for r in roots}

    # get_test_results needs pandas, whose numpy carries a license the
    # policy does not list (0BSD); these are the reads it makes.
    selected = list(
        client.list_runs(
            project_id=project.id,
            is_root=True,
            select=[
                "id",
                "reference_example_id",
                "inputs",
                "outputs",
                "error",
                "feedback_stats",
                "start_time",
                "end_time",
            ],
        )
    )
    assert len(selected) == len(roots)
    for run in selected:
        assert run.outputs is not None
        assert "answer" in run.outputs
        assert run.inputs["question"]
        assert run.feedback_stats is not None
        assert {"exact", "judge", "short"} <= set(run.feedback_stats)
    references = list(client.list_examples(example_ids=[r.reference_example_id for r in selected]))
    assert {e.id for e in references} == {r.reference_example_id for r in selected}
    assert all(e.outputs is not None and "answer" in e.outputs for e in references)

    # orrery's API: the experiment with its aggregates.
    page = api.get(orrery_endpoint, "/experiments", dataset_id=str(dataset.id))
    [experiment] = page["items"]
    assert experiment["id"] == str(project.id)
    assert experiment["status"] == "finished"
    assert experiment["repetitions"] == REPETITIONS
    assert experiment["example_count"] == len(QUESTIONS)
    assert experiment["dataset_version"] == 1
    aggregates = experiment["aggregates"]
    assert aggregates["run_count"] == len(roots)
    assert aggregates["error_count"] == 0
    assert aggregates["total_tokens"] > 0
    assert aggregates["latency_p50_ms"] > 0
    assert {"exact", "judge", "short"} <= set(aggregates["feedback_stats"])
    assert aggregates["feedback_stats"]["exact"]["n"] == len(roots)
    assert "accuracy" in aggregates["summary_feedback_stats"]
    assert api.get(orrery_endpoint, f"/experiments/{project.id}") == experiment


def test_aevaluate_and_evaluate_compare_side_by_side(
    orrery_endpoint: str, llm_provider: providers.Provider
) -> None:
    client = ls.client(orrery_endpoint)
    dataset = _dataset(client, "aevaluate")
    openai = wrap_openai(
        OpenAI(base_url=providers.base_url(), api_key=os.environ[providers.key_env()])
    )
    async_openai = wrap_openai(
        AsyncOpenAI(base_url=providers.base_url(), api_key=os.environ[providers.key_env()])
    )

    def target(inputs: dict) -> dict:
        completion = openai.chat.completions.create(**_ask(inputs["question"], 5))
        return {"answer": (completion.choices[0].message.content or "").strip()}

    async def async_target(inputs: dict) -> dict:
        completion = await async_openai.chat.completions.create(**_ask(inputs["question"], 5))
        return {"answer": (completion.choices[0].message.content or "").strip()}

    async def async_judge(inputs: dict, outputs: dict, reference_outputs: dict) -> dict:
        prompt = _judge_prompt(inputs, outputs, reference_outputs)
        completion = await async_openai.chat.completions.create(**_ask(prompt, 2))
        verdict = (completion.choices[0].message.content or "").strip().lower()
        return {"key": "judge", "score": verdict.startswith("y")}

    def judge(inputs: dict, outputs: dict, reference_outputs: dict) -> dict:
        prompt = _judge_prompt(inputs, outputs, reference_outputs)
        completion = openai.chat.completions.create(**_ask(prompt, 2))
        verdict = (completion.choices[0].message.content or "").strip().lower()
        return {"key": "judge", "score": verdict.startswith("y")}

    async def run_async() -> str:
        results = await aevaluate(
            async_target,
            data=dataset.name,
            evaluators=[exact, async_judge],
            summary_evaluators=[accuracy],
            experiment_prefix="e2e-aevaluate",
            num_repetitions=REPETITIONS,
            max_concurrency=2,
            client=client,
        )
        return results.experiment_name

    async_name = asyncio.run(run_async())
    sync_results = evaluate(
        target,
        data=dataset.name,
        evaluators=[exact, judge],
        summary_evaluators=[accuracy],
        experiment_prefix="e2e-evaluate-baseline",
        num_repetitions=REPETITIONS,
        client=client,
    )
    client.flush()
    async_project, async_roots = _check_experiment(
        client, orrery_endpoint, async_name, dataset, "judge"
    )
    sync_project, _ = _check_experiment(
        client, orrery_endpoint, sync_results.experiment_name, dataset, "judge"
    )

    # The comparison: one row per example, both experiments' repetitions
    # side by side with their feedback; pages of one row.
    examples = sorted(
        (e.id for e in client.list_examples(dataset_id=dataset.id)), key=lambda i: i.bytes
    )
    ids = [str(async_project.id), str(sync_project.id)]
    rows = []
    body: dict[str, Any] = {"experiment_ids": ids, "limit": 1}
    while True:
        page = api.post(orrery_endpoint, "/experiments/compare", body)
        assert [e["id"] for e in page["experiments"]] == ids
        assert all(e["status"] == "finished" for e in page["experiments"])
        rows.extend(page["rows"])
        if page["next_cursor"] is None:
            break
        body["cursor"] = page["next_cursor"]
    assert page["dataset_id"] == str(dataset.id)
    assert [row["example_id"] for row in rows] == [str(e) for e in examples]
    root_ids = {str(r.id) for r in async_roots}
    for row in rows:
        assert row["inputs_preview"].startswith('{"question":')
        assert row["reference_outputs_preview"].startswith('{"answer":')
        for experiment_id in ids:
            runs = row["results"][experiment_id]
            assert len(runs) == REPETITIONS
            for run in runs:
                assert run["status"] == "success"
                assert '"answer"' in run["outputs_preview"]
                assert run["total_tokens"] > 0
                assert {"exact", "judge"} <= set(run["feedback"])
                [judged] = run["feedback"]["judge"]
                assert judged["source_run_id"] is not None
                if experiment_id == ids[0]:
                    assert run["run_id"] in root_ids
    # Restricted to one key.
    only = api.post(
        orrery_endpoint,
        "/experiments/compare",
        {"experiment_ids": ids, "feedback_keys": ["exact"]},
    )
    for row in only["rows"]:
        for runs in row["results"].values():
            assert all(set(run["feedback"]) == {"exact"} for run in runs)
    assert set(only["experiments"][0]["aggregates"]["feedback_stats"]) == {"exact"}


def test_evaluate_retries_a_taken_experiment_name(
    orrery_endpoint: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A taken experiment name is 409, and the SDK retries with a suffix."""
    client = ls.client(orrery_endpoint)
    dataset = _dataset(client, "evaluate-409")
    prefix = ls.unique_project("taken")
    taken = uuid.uuid4()
    client.create_project(f"{prefix}-{taken.hex[:8]}")
    calls = []

    def uuid4() -> uuid.UUID:
        calls.append(None)
        return taken if len(calls) == 1 else uuid.uuid4()

    # The runner names experiments with its module's uuid.uuid4 only.
    monkeypatch.setattr(_runner, "uuid", types.SimpleNamespace(UUID=uuid.UUID, uuid4=uuid4))
    results = evaluate(
        lambda inputs: {"answer": "4"},
        data=dataset.name,
        evaluators=[exact],
        experiment_prefix=prefix,
        client=client,
    )
    client.flush()
    name = results.experiment_name
    assert name.startswith(f"{prefix}-{taken.hex[:8]}-")
    assert len(name) == len(prefix) + 1 + 8 + 1 + 6
    project = client.read_project(project_name=name)
    assert project.reference_dataset_id == dataset.id
    assert len(list(client.list_runs(project_id=project.id, is_root=True))) == len(QUESTIONS)


def test_evaluate_on_an_existing_experiment_reads_every_page(orrery_endpoint: str) -> None:
    """``evaluate()`` on an existing experiment of more root runs than a
    ``/runs/query`` page holds (100) follows the cursors to the end.
    A code target, so no LLM is called."""
    client = ls.client(orrery_endpoint)
    dataset = client.create_dataset(ls.unique_project("evaluate-pages"))
    count = 60
    client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {"inputs": {"question": f"What is {i}+{i}?"}, "outputs": {"answer": str(2 * i)}}
            for i in range(count)
        ],
    )

    def target(inputs: dict) -> dict:
        left = inputs["question"].removeprefix("What is ").split("+")[0]
        return {"answer": str(2 * int(left))}

    first = evaluate(
        target,
        data=dataset.name,
        evaluators=[exact],
        experiment_prefix="e2e-evaluate-pages",
        num_repetitions=REPETITIONS,
        max_concurrency=8,
        client=client,
    )
    client.flush()
    roots = list(client.list_runs(project_name=first.experiment_name, is_root=True))
    assert len(roots) == count * REPETITIONS

    again = evaluate(first.experiment_name, evaluators=[short], client=client)
    client.flush()
    assert len(list(again)) == count * REPETITIONS
    added = list(client.list_feedback(run_ids=[r.id for r in roots], feedback_key=["short"]))
    assert {f.run_id for f in added} == {r.id for r in roots}

    # The comparison pages over all 60 examples, 50 at a time.
    project = client.read_project(project_name=first.experiment_name)
    body: dict[str, Any] = {"experiment_ids": [str(project.id)]}
    page = api.post(orrery_endpoint, "/experiments/compare", body)
    assert len(page["rows"]) == 50
    body["cursor"] = page["next_cursor"]
    rest = api.post(orrery_endpoint, "/experiments/compare", body)
    assert len(rest["rows"]) == count - 50
    assert rest["next_cursor"] is None
    [experiment] = rest["experiments"]
    assert experiment["aggregates"]["run_count"] == count * REPETITIONS
    assert experiment["aggregates"]["feedback_stats"]["short"]["n"] == count * REPETITIONS
