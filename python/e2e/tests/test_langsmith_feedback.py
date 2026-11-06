"""Feedback through the langsmith SDK (docs/contracts/langsmith-compat.md
section 6): batched (a ``feedback.*`` part of /runs/multipart) and direct
(``POST /feedback``) creates, reads, lists, updates and deletes; feedback
sent before its run; project-level feedback, as summary evaluators write
it; feedback filters through ``list_runs``; and the feedback of an LLM
judge called through the selected LLM provider.

The judge test skips without a usable provider key; it is a few tokens.
"""

from __future__ import annotations

import datetime
import os
import uuid

import pytest
from langsmith import traceable, tracing_context
from langsmith.utils import LangSmithError, LangSmithNotFoundError
from langsmith.wrappers import wrap_openai
from openai import OpenAI

from orrery_e2e import api, llm_model, providers
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]


@traceable(name="answer")
def answer(question: str) -> str:
    return "4" if "2+2" in question else "?"


def test_feedback_round_trips_through_both_paths(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    name = ls.unique_project("feedback")
    run_id = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=name):
        answer("2+2?", langsmith_extra={"run_id": run_id})
    client.flush()
    project = client.read_project(project_name=name)
    run = client.read_run(run_id)

    # Batched: with trace_id the SDK sends a feedback.{id} multipart part.
    batched = uuid.uuid4()
    client.create_feedback(
        run_id=run_id,
        trace_id=run_id,
        key="correctness",
        score=0.75,
        comment="close",
        feedback_id=batched,
        session_id=project.id,
        start_time=run.start_time,
    )
    # Direct: without trace_id it is POST /feedback.
    direct = uuid.uuid4()
    client.create_feedback(
        run_id=run_id,
        key="helpfulness",
        score=True,
        value="yes",
        correction={"answer": "4"},
        feedback_id=direct,
        session_id=project.id,
    )
    client.flush()

    first = client.read_feedback(batched)
    assert first.key == "correctness"
    assert first.score == 0.75
    assert first.comment == "close"
    assert first.run_id == run_id
    assert first.trace_id == run_id
    assert first.session_id == project.id
    assert first.feedback_source is not None
    assert first.feedback_source.type == "api"
    second = client.read_feedback(direct)
    assert second.score is True
    assert second.value == "yes"
    assert second.correction == {"answer": "4"}
    assert second.trace_id == run.trace_id

    listed = {f.id for f in client.list_feedback(run_ids=[run_id])}
    assert listed == {batched, direct}
    by_key = [f.id for f in client.list_feedback(run_ids=[run_id], feedback_key=["correctness"])]
    assert by_key == [batched]
    assert {f.id for f in client.list_feedback(run_ids=[run_id], feedback_source_type=["api"])} == {
        batched,
        direct,
    }
    assert {f.id for f in client.list_feedback(run_ids=[run_id], limit=1)} <= {batched, direct}

    # Updates leave what they do not name.
    client.update_feedback(batched, score=0.5, comment="revised")
    updated = client.read_feedback(batched)
    assert (updated.score, updated.comment, updated.key) == (0.5, "revised", "correctness")
    assert updated.created_at == first.created_at
    assert updated.modified_at >= first.modified_at

    # The run carries its feedback stats.
    stats = client.read_run(run_id).feedback_stats
    assert stats is not None
    assert stats["correctness"]["n"] == 1
    assert stats["correctness"]["avg"] == 0.5
    assert stats["helpfulness"]["values"] == {"yes": 1}

    # Feedback filters through list_runs.
    def found(filter_text: str) -> list[uuid.UUID]:
        return [r.id for r in client.list_runs(project_name=name, filter=filter_text)]

    assert found('and(eq(feedback_key, "correctness"), gte(feedback_score, 0.5))') == [run_id]
    assert found('and(eq(feedback_key, "correctness"), gt(feedback_score, 0.5))') == []
    assert found('and(eq(feedback_key, "helpfulness"), eq(feedback_value, "yes"))') == [run_id]
    assert found('and(eq(feedback_key, "helpfulness"), eq(feedback_score, true))') == [run_id]
    assert found('eq(feedback_key, "missing")') == []

    # Deleted feedback is gone.
    client.delete_feedback(direct)
    with pytest.raises(LangSmithNotFoundError):
        client.read_feedback(direct)
    assert [f.id for f in client.list_feedback(run_ids=[run_id])] == [batched]

    # orrery's API sees the same feedback.
    stored = api.get(orrery_endpoint, "/feedback", run_id=str(run_id))
    assert [item["id"] for item in stored["items"]] == [str(batched)]
    assert stored["items"][0]["project_id"] == str(project.id)


def test_feedback_before_its_run_and_on_the_project(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    name = ls.unique_project("feedback-early")
    project = client.create_project(name)
    run_id = uuid.uuid4()

    # Feedback on a run orrery has not seen: accepted, never 404.
    early = client.create_feedback(
        run_id=run_id,
        key="early",
        score=1,
        session_id=project.id,
        start_time=datetime.datetime.now(datetime.UTC),
        stop_after_attempt=1,
    )
    with tracing_context(enabled=True, client=client, project_name=name):
        answer("2+2?", langsmith_extra={"run_id": run_id})
    client.flush()
    assert client.read_feedback(early.id).run_id == run_id
    runs = list(
        client.list_runs(
            project_name=name, filter='and(eq(feedback_key, "early"), eq(feedback_score, 1))'
        )
    )
    assert [r.id for r in runs] == [run_id]
    assert runs[0].feedback_stats is not None
    assert runs[0].feedback_stats["early"]["n"] == 1

    # Project-level feedback, as summary evaluators write it (run_id null).
    summary = client.create_feedback(project_id=project.id, key="f1", score=0.9)
    read = client.read_feedback(summary.id)
    assert read.run_id is None
    assert read.session_id == project.id
    with_stats = client.read_project(project_id=project.id, include_stats=True)
    assert with_stats.session_feedback_stats is not None
    assert with_stats.session_feedback_stats["f1"]["avg"] == pytest.approx(0.9)
    assert with_stats.feedback_stats is not None
    assert with_stats.feedback_stats["early"]["n"] == 1

    # A key with a config: feedback that does not fit it is refused.
    client.create_feedback(
        run_id=run_id,
        key="verdict",
        score=1,
        value="Pass",
        session_id=project.id,
        feedback_config={
            "type": "categorical",
            "categories": [{"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}],
        },
    )
    with pytest.raises(LangSmithError, match="422"):
        client.create_feedback(run_id=run_id, key="verdict", score=0.5, session_id=project.id)
    configs = api.get(orrery_endpoint, "/feedback-configs")["items"]
    verdict = next(c for c in configs if c["feedback_key"] == "verdict")
    assert verdict["config"]["type"] == "categorical"
    client.delete_project(project_id=str(project.id))


def test_an_llm_judge_scores_a_run_through_provider(
    orrery_endpoint: str, llm_provider: providers.Provider
) -> None:
    """A tiny LLM-as-judge: the judge call is traced as its own run, and
    its verdict becomes model feedback on the judged run pointing at it."""
    client = ls.client(orrery_endpoint)
    name = ls.unique_project("judge")
    target_id, judge_id = uuid.uuid4(), uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=name):
        answer("2+2?", langsmith_extra={"run_id": target_id})
    openai = wrap_openai(
        OpenAI(base_url=providers.base_url(), api_key=os.environ[providers.key_env()])
    )

    @traceable(name="judge")
    def judge(question: str, response: str) -> str:
        completion = openai.chat.completions.create(
            model=llm_model(),
            messages=[
                {
                    "role": "user",
                    "content": f"Q: {question} A: {response}. Correct? Reply yes or no.",
                }
            ],
            max_tokens=3,
        )
        return (completion.choices[0].message.content or "").strip().lower()

    with tracing_context(enabled=True, client=client, project_name="evaluators"):
        verdict = judge("2+2?", "4", langsmith_extra={"run_id": judge_id})
    client.flush()
    target = client.read_run(target_id)
    project = client.read_project(project_name=name)
    feedback = client.create_feedback(
        run_id=target_id,
        trace_id=target_id,
        key="judged_correct",
        score=1 if verdict.startswith("yes") else 0,
        value=verdict[:20],
        feedback_source_type="model",
        source_run_id=judge_id,
        session_id=project.id,
        start_time=target.start_time,
    )
    client.flush()

    stored = client.read_feedback(feedback.id)
    assert stored.feedback_source is not None
    assert stored.feedback_source.type == "model"
    assert stored.feedback_source.metadata is not None
    assert stored.feedback_source.metadata["__run"]["run_id"] == str(judge_id)
    assert stored.score in (0, 1)
    item = api.get(orrery_endpoint, f"/feedback/{feedback.id}")
    assert item["source_run_id"] == str(judge_id)
    assert item["source_type"] == "model"
    # The judge's own trace is stored, with its model call.
    judge_run = client.read_run(judge_id)
    assert judge_run.name == "judge"
    assert judge_run.total_tokens is not None
    assert judge_run.total_tokens > 0
