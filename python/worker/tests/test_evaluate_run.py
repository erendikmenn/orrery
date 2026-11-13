"""``evaluate_run`` against a fake orrery: the reads its job key makes,
the evaluator run tree it ingests, the feedback it writes, and how
evaluator errors, transient failures and dry runs end."""

from __future__ import annotations

import dataclasses
import datetime
import json
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY

from orrery_worker.evaluators import sandbox
from orrery_worker.evaluators.sandbox import SandboxPolicy
from orrery_worker.jobs import FatalError, LeasedJob, RetryableError
from orrery_worker.kinds.evaluate_run import evaluate_run
from orrery_worker.llm import ChatResult, CredentialUnusableError, Usage
from orrery_worker.registry import JobContext

pytestmark = pytest.mark.anyio

URL = "http://orrery"
RUN = "11111111-1111-7111-8111-111111111111"
TRACE = "22222222-2222-7222-8222-222222222222"
EVALUATOR_RUN = "33333333-3333-7333-8333-333333333333"

JUDGE = {
    "evaluator_id": "e1",
    "revision": 2,
    "name": "correctness",
    "kind": "llm_judge",
    "config": {
        "messages": [{"role": "user", "content": "Q {{inputs.q}} A {{outputs.a}}"}],
        "output_schema": {
            "type": "object",
            "properties": {"reasoning": {"type": "string"}, "correct": {"type": "boolean"}},
        },
        "comment_field": "reasoning",
        "model": "fake/model",
    },
    "provider_credential_id": "c1",
    "feedback_keys": ["correct"],
    "created_at": "2026-10-29T00:00:00Z",
}


class Orrery:
    """The job-key endpoints of orrery, recording what they get."""

    def __init__(self, evaluator: dict[str, Any] = JUDGE, feedback_status: int = 201) -> None:
        self.evaluator = evaluator
        self.feedback_status = feedback_status
        self.batches: list[dict[str, Any]] = []
        self.feedback: list[dict[str, Any]] = []
        self.paths: list[str] = []

    def handle(self, request: httpx.Request) -> httpx.Response:
        assert request.headers["x-api-key"] == JOB_KEY
        path = request.url.path
        self.paths.append(path)
        if path.startswith("/api/v1/evaluators/"):
            return httpx.Response(200, json=self.evaluator)
        if path == f"/api/v1/runs/{RUN}":
            assert request.url.params["trace_id"] == TRACE
            return httpx.Response(
                200,
                json={
                    "id": RUN,
                    "trace_id": TRACE,
                    "name": "agent",
                    "run_type": "chain",
                    "status": "success",
                    "inputs": {"offloaded": False, "value": {"q": "2+2?"}},
                    "outputs": {"offloaded": True, "preview": "{", "size_bytes": 20},
                    "extra": {"offloaded": False, "value": {"metadata": {"user": "u"}}},
                    "tags": ["t"],
                    "start_time": "2026-10-29T00:00:00Z",
                },
            )
        if path == f"/api/v1/runs/{RUN}/payloads/outputs":
            return httpx.Response(200, json={"a": "4"})
        if path == "/langsmith/runs/batch":
            self.batches.append(json.loads(request.content))
            return httpx.Response(202, json={})
        if path == "/api/v1/feedback":
            body = json.loads(request.content)
            self.feedback.append(body)
            if self.feedback_status != 201:
                return httpx.Response(
                    self.feedback_status, json={"error": {"code": "invalid", "message": "x"}}
                )
            return httpx.Response(201, json={"id": f"f-{body['key']}"})
        return httpx.Response(404, json={"error": {"code": "not_found", "message": "x"}})


class LLM:
    def __init__(self, content: str, error: Exception | None = None) -> None:
        self.content = content
        self.error = error

    async def chat(self, messages: list[dict[str, Any]], **_: Any) -> ChatResult:
        if self.error is not None:
            raise self.error
        return ChatResult(
            content=self.content,
            model="fake/model",
            usage=Usage(12, 3),
            raw={"choices": [{"message": {"content": self.content}}]},
        )


def leased(attempt: int = 1, max_attempts: int = 5, **payload: Any) -> LeasedJob:
    return LeasedJob(
        id="job-1",
        workspace_id="ws",
        kind="evaluate_run",
        payload={
            "evaluator": {"id": "e1", "revision": 2},
            "run": {"id": RUN, "trace_id": TRACE, "project_id": "p1", "start_time": "x"},
            "evaluator_run_id": EVALUATOR_RUN,
            "evaluators_project": "evaluators",
            "rule_id": "r1",
            "dry_run": False,
            **payload,
        },
        attempt=attempt,
        max_attempts=max_attempts,
        idempotency_key="rule:r1:run:x:evaluator:e1",
        locked_until=None,
        first_leased_at=datetime.datetime(2026, 10, 29, 1, 2, 3, 456789, tzinfo=datetime.UTC),
        job_key=JOB_KEY,
    )


async def run(orrery: Orrery, llm: LLM, job: LeasedJob) -> dict[str, Any]:
    api = httpx.AsyncClient(
        base_url=f"{URL}/api/v1",
        headers={"x-api-key": JOB_KEY},
        transport=httpx.MockTransport(orrery.handle),
    )
    async with api:
        return await evaluate_run(JobContext(job=job, llm=llm, api=api, url=URL))


async def test_a_judge_scores_the_run_traces_itself_and_writes_feedback() -> None:
    orrery = Orrery()
    result = await run(orrery, LLM('{"reasoning": "right", "correct": true}'), leased())
    assert result == {"feedback_ids": ["f-correct"], "evaluator_run_id": EVALUATOR_RUN}
    assert "/api/v1/evaluators/e1/revisions/2" in orrery.paths
    [feedback] = orrery.feedback
    assert feedback["run_id"] == RUN
    assert feedback["score"] is True
    assert feedback["comment"] == "right"
    assert feedback["source_run_id"] == EVALUATOR_RUN
    assert feedback["extra"]["evaluator"] == {"id": "e1", "revision": 2, "name": "correctness"}
    assert "error" not in feedback["extra"]
    [batch] = orrery.batches
    root, call, attempt = batch["post"]
    assert attempt["parent_run_id"] == EVALUATOR_RUN
    assert root["id"] == EVALUATOR_RUN
    assert root["trace_id"] == EVALUATOR_RUN
    assert root["session_name"] == "evaluators"
    assert root["start_time"] == "2026-10-29T01:02:03.456789Z"
    assert root["dotted_order"] == "20261029T010203456789Z" + EVALUATOR_RUN
    assert root["extra"]["metadata"]["orrery_job_id"] == "job-1"
    assert call["parent_run_id"] == EVALUATOR_RUN
    assert call["run_type"] == "llm"
    assert call["dotted_order"].startswith(root["dotted_order"] + ".")
    assert call["inputs"]["messages"][0]["content"] == "Q 2+2? A 4"
    assert call["outputs"]["usage_metadata"] == {
        "input_tokens": 12,
        "output_tokens": 3,
        "total_tokens": 15,
    }
    assert call["extra"]["metadata"]["ls_model_name"] == "fake/model"
    [end] = batch["patch"]
    assert end["outputs"]["results"][0]["key"] == "correct"
    assert "error" not in end


async def test_an_invalid_answer_is_error_feedback_and_a_failed_job() -> None:
    orrery = Orrery()
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("I think it is right"), leased())
    assert "evaluator error" in str(raised.value)
    assert "I think" not in str(raised.value)
    [feedback] = orrery.feedback
    assert feedback["extra"]["error"] is True
    assert "I think it is right" in feedback["comment"]
    assert orrery.batches[0]["patch"][0]["outputs"]["outcome"] == "error"
    assert "error" in orrery.batches[0]["post"][-1]


async def test_transient_failures_retry_until_the_last_attempt() -> None:
    orrery = Orrery()
    busy = RetryableError("the LLM proxy answered 429 (rate_limited)", 3.0)
    with pytest.raises(RetryableError):
        await run(orrery, LLM("", busy), leased(attempt=1))
    assert orrery.feedback == []
    assert orrery.batches  # the attempt is traced
    with pytest.raises(FatalError):
        await run(orrery, LLM("", busy), leased(attempt=5))
    [feedback] = orrery.feedback
    assert feedback["extra"]["error"] is True


async def test_an_unusable_credential_is_error_feedback_and_no_retry() -> None:
    orrery = Orrery()
    refused = CredentialUnusableError("the LLM proxy answered 422 (unprocessable)")
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("", refused), leased(attempt=1))
    assert not isinstance(raised.value, RetryableError)
    assert "credential is unusable" in str(raised.value)
    [feedback] = orrery.feedback
    assert feedback["key"] == "correct"
    assert feedback["extra"]["error"] is True
    assert feedback["comment"] == str(refused)
    [batch] = orrery.batches
    assert batch["post"][-1]["error"] == str(refused)
    assert batch["patch"][0]["outputs"]["outcome"] == "error"


async def test_a_dry_run_reports_without_writing() -> None:
    definition = {
        "name": "draft",
        "kind": "code",
        "config_json": json.dumps(
            {"source": "def evaluate(run, example):\n    return {'score': run['inputs']['q']}\n"}
        ),
        "feedback_keys": ["k"],
    }
    orrery = Orrery()
    result = await run(orrery, LLM(""), leased(evaluator={"definition": definition}, dry_run=True))
    assert orrery.feedback == []
    assert not any(path.startswith("/api/v1/evaluators/") for path in orrery.paths)
    [preview] = result["feedback"]
    assert preview["key"] == "k"
    assert preview["is_error"] is True  # a string is not a score
    assert result["feedback_ids"] == []


async def test_feedback_that_does_not_fit_its_config_is_an_evaluator_error() -> None:
    orrery = Orrery(feedback_status=400)
    with pytest.raises(FatalError):
        await run(orrery, LLM('{"reasoning": "r", "correct": false}'), leased())


@pytest.mark.parametrize("failed_attempt", [1, 5])
async def test_a_successful_retry_does_not_keep_the_previous_root_error(
    failed_attempt: int,
) -> None:
    orrery = Orrery()
    busy = RetryableError("temporary provider failure")
    with pytest.raises(RetryableError if failed_attempt == 1 else FatalError):
        await run(orrery, LLM("", busy), leased(attempt=failed_attempt))
    await run(
        orrery,
        LLM('{"reasoning": "recovered", "correct": true}'),
        leased(attempt=failed_attempt + 1, max_attempts=10),
    )
    # The canonical merge ignores omitted and null fields. Replaying the
    # root updates must not retain an attempt's error after success.
    root: dict[str, Any] = {}
    for batch in orrery.batches:
        for patch in batch["patch"]:
            if patch["id"] == EVALUATOR_RUN:
                root.update({key: value for key, value in patch.items() if value is not None})
    assert root.get("error") is None
    assert root["outputs"]["results"][0]["score"] is True


async def test_unicode_dry_run_results_fit_the_aggregate_completion_byte_limit() -> None:
    keys = [f"key_{index}" for index in range(20)]
    definition = {
        "name": "unicode",
        "kind": "code",
        "config_json": json.dumps(
            {
                "source": "def evaluate(run, example):\n"
                f"    return {{'results': [{{'key': key, 'value': '😀' * 1500, "
                f"'comment': '😀' * 1500}} for key in {keys!r}]}}\n"
            }
        ),
        "feedback_keys": keys,
    }
    result = await run(
        Orrery(), LLM(""), leased(evaluator={"definition": definition}, dry_run=True)
    )
    assert [entry["key"] for entry in result["feedback"]] == keys
    assert len(json.dumps(result, ensure_ascii=False).encode("utf-8")) <= 65_536
    assert len(json.dumps(result).encode("utf-8")) <= 65_536


async def test_rule_and_runner_evaluations_keep_distinct_provenance() -> None:
    orrery = Orrery()
    rule = leased(experiment_id="experiment")
    runner = dataclasses.replace(
        leased(rule_id=None, experiment_id="experiment"),
        id="runner-job",
        idempotency_key="experiment:experiment:run:x:evaluator:e1",
    )
    for job in (rule, runner, rule, runner):
        await run(orrery, LLM('{"reasoning": "right", "correct": true}'), job)
    first_rule, first_runner, retry_rule, retry_runner = orrery.feedback
    assert first_rule["extra"]["job_id"] != first_runner["extra"]["job_id"]
    assert first_rule["extra"] == retry_rule["extra"]
    assert first_runner["extra"] == retry_runner["extra"]
    assert first_rule["run_id"] == first_runner["run_id"] == RUN
    assert first_rule["extra"]["evaluator"] == first_runner["extra"]["evaluator"]
    assert first_rule["extra"]["trigger"] == "rule"
    assert first_rule["extra"]["rule_id"] == "r1"
    assert first_runner["extra"]["trigger"] == "runner"
    assert "rule_id" not in first_runner["extra"]
    assert first_runner["extra"]["experiment_id"] == "experiment"
    assert first_rule["extra"]["experiment_id"] == "experiment"


@pytest.mark.parametrize(
    "policy",
    [
        pytest.param(
            SandboxPolicy(isolate_network=True),
            marks=pytest.mark.skipif(
                sandbox.network_gap() is not None,
                reason="this kernel cannot isolate the network (Landlock ABI 4)",
            ),
        ),
        SandboxPolicy(isolate_network=False),
        SandboxPolicy(isolate_network=False, refusal="no Landlock here; set the setting"),
    ],
    ids=["network-isolated", "weak", "refused"],
)
async def test_a_code_evaluator_says_how_its_sandbox_ran_and_why_it_was_refused(
    monkeypatch: pytest.MonkeyPatch, policy: SandboxPolicy
) -> None:
    # ADR 0043: the evaluator run's metadata names the sandbox state, and a
    # worker whose kernel cannot isolate the network refuses the code
    # evaluator with an error preview that says why (the dry run's answer).
    monkeypatch.setattr(sandbox, "_configured", policy)
    definition = {
        "name": "draft",
        "kind": "code",
        "config_json": json.dumps(
            {"source": "def evaluate(run, example):\n    return {'score': 1}\n"}
        ),
        "feedback_keys": ["k"],
    }
    orrery = Orrery()
    result = await run(orrery, LLM(""), leased(evaluator={"definition": definition}, dry_run=True))
    [batch] = orrery.batches
    root = batch["post"][0]
    assert root["extra"]["metadata"]["orrery_code_sandbox"] == policy.state
    [preview] = result["feedback"]
    if policy.refusal is None:
        assert preview["is_error"] is False
        assert preview["score"] == 1
    else:
        assert preview["is_error"] is True
        assert preview["comment"] == policy.refusal
