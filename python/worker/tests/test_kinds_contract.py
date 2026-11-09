"""The job kinds field by field: what a credential check calls, what an
experiment target ingests, and what an evaluation writes on each path."""

from __future__ import annotations

import datetime
import importlib
import json
import logging
import uuid
from collections.abc import Iterator
from types import SimpleNamespace
from typing import Any

import httpx
import pytest
from fake_orrery import JOB_KEY
from test_evaluate_run import EVALUATOR_RUN, JUDGE, LLM, RUN, TRACE, URL, Orrery, leased, run

from orrery_worker.evaluators.results import EvaluatorError, FeedbackResult
from orrery_worker.job_api import JobApi
from orrery_worker.jobs import FatalError, LeasedJob, RetryableError
from orrery_worker.kinds import register_builtin
from orrery_worker.kinds.credential_check import DEFAULT_PROMPT, credential_check
from orrery_worker.kinds.run_experiment_target import MAX_PROMPT_BYTES, run_experiment_target
from orrery_worker.llm import (
    ChatResult,
    CredentialUnusableError,
    LeaseEndedError,
    ProviderRefusedError,
    Usage,
)
from orrery_worker.registry import JobContext, Registry

pytestmark = pytest.mark.anyio

# The package re-exports each kind's function under the module's own name.
evaluate_module: Any = importlib.import_module("orrery_worker.kinds.evaluate_run")
credential_module: Any = importlib.import_module("orrery_worker.kinds.credential_check")

ANSWER = '{"reasoning": "because", "correct": true}'


class ChatLLM:
    """Records the messages and options of each call."""

    def __init__(self, content: str = "OK", model: str = "answered/model") -> None:
        self.content = content
        self.model = model
        self.calls: list[tuple[list[dict[str, Any]], dict[str, Any]]] = []

    async def chat(self, messages: list[dict[str, Any]], **options: Any) -> ChatResult:
        self.calls.append((messages, options))
        return ChatResult(self.content, self.model, Usage(1, 1), {"choices": []})


def context(job: LeasedJob, llm: Any) -> JobContext:
    return JobContext(job=job, llm=llm, api=httpx.AsyncClient(), url=URL)


def check_job(**payload: Any) -> LeasedJob:
    return LeasedJob(
        id="j",
        workspace_id="w",
        kind="credential_check",
        payload=payload,
        attempt=1,
        idempotency_key="i",
        locked_until=None,
        job_key=JOB_KEY,
    )


async def test_a_credential_check_uses_the_payload_prompt_and_limits() -> None:
    llm = ChatLLM()
    result = await credential_check(
        context(check_job(prompt="hello", max_tokens=9, model="pay/model"), llm)
    )
    assert llm.calls == [
        ([{"role": "user", "content": "hello"}], {"max_tokens": 9, "temperature": 0})
    ]
    assert result["ok"] is True
    assert result["model"] == "pay/model"


async def test_a_credential_check_falls_back_to_defaults() -> None:
    llm = ChatLLM()
    result = await credential_check(context(check_job(prompt=1, max_tokens="x", model=2), llm))
    assert llm.calls == [
        ([{"role": "user", "content": DEFAULT_PROMPT}], {"max_tokens": 16, "temperature": 0})
    ]
    assert result["model"] == "answered/model"
    assert DEFAULT_PROMPT == "Reply with the word OK."


async def test_a_credential_check_measures_latency_in_milliseconds(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clock = iter([100.0, 100.1234567])
    # The module's own reference: the event loop reads the real clock.
    monkeypatch.setattr(credential_module, "time", SimpleNamespace(monotonic=lambda: next(clock)))
    result = await credential_check(context(check_job(), ChatLLM()))
    assert result == {"ok": True, "model": "answered/model", "latency_ms": 123.457}


def test_the_builtin_kinds_are_the_three_this_package_runs() -> None:
    registry = Registry()
    register_builtin(registry)
    assert registry.handler("credential_check") is credential_check
    assert registry.handler("evaluate_run") is evaluate_module.evaluate_run
    assert registry.handler("run_experiment_target") is run_experiment_target


# --- run_experiment_target --------------------------------------------


EXAMPLE_ID = "33333333-3333-7333-8333-333333333333"
FIRST_LEASED = datetime.datetime(2026, 10, 29, 1, 0, tzinfo=datetime.UTC)


class TargetApi:
    def __init__(self, status: int = 200, batch_status: int = 202) -> None:
        self.status = status
        self.batch_status = batch_status
        self.batches: list[dict[str, Any]] = []
        self.requests: list[httpx.Request] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        if request.url.path == "/langsmith/runs/batch":
            self.batches.append(json.loads(request.content))
            return httpx.Response(self.batch_status, json={})
        if self.status != 200:
            return httpx.Response(self.status, json={"error": {"code": "not_found"}})
        return httpx.Response(
            200,
            json={
                "id": EXAMPLE_ID,
                "dataset_id": "d",
                "inputs": {"q": "2+2"},
                "outputs": {"a": "4"},
                "metadata": {"persona": "terse"},
            },
        )


def target_job(target: dict[str, Any], **top: Any) -> LeasedJob:
    payload = {
        "run_id": RUN,
        "experiment_id": "exp-1",
        "repetition": 2,
        "example": {"dataset_id": "d", "id": EXAMPLE_ID, "version": 3},
        "target_json": json.dumps(target),
    }
    fields: dict[str, Any] = {
        "id": "target-job",
        "workspace_id": "w",
        "kind": "run_experiment_target",
        "payload": payload,
        "attempt": 2,
        "idempotency_key": "i",
        "locked_until": None,
        "job_key": JOB_KEY,
        "first_leased_at": FIRST_LEASED,
        **top,
    }
    return LeasedJob(**fields)


TARGET = {
    "kind": "chat_completion",
    "model": "fake/model",
    "messages": [
        {"role": "system", "content": "Be {{metadata.persona}}."},
        {"role": "user", "content": "{{inputs.q}}"},
    ],
    "max_tokens": 8,
    "temperature": 0.5,
    "top_p": 0.9,
    "seed": 7,
    "stop": ["END"],
}


async def run_target(api: TargetApi, llm: Any, job: LeasedJob) -> dict[str, Any]:
    client = httpx.AsyncClient(base_url=f"{URL}/api/v1", transport=httpx.MockTransport(api))
    async with client:
        return await run_experiment_target(JobContext(job=job, llm=llm, api=client, url=URL))


async def test_a_target_renders_and_calls_with_its_parameters() -> None:
    llm = ChatLLM("4")
    api = TargetApi()
    result = await run_target(api, llm, target_job(TARGET))
    assert result == {"run_id": RUN}
    assert llm.calls == [
        (
            [
                {"role": "system", "content": "Be terse."},
                {"role": "user", "content": "2+2"},
            ],
            {
                "max_tokens": 8,
                "temperature": 0.5,
                "response_format": None,
                "top_p": 0.9,
                "seed": 7,
                "stop": ["END"],
            },
        )
    ]
    example_request = api.requests[0]
    assert example_request.url.path == f"/api/v1/datasets/d/examples/{EXAMPLE_ID}"
    assert example_request.url.params["version"] == "3"
    [batch] = api.batches
    root = batch["post"][0]
    assert root["id"] == RUN
    assert root["name"] == "experiment target"
    assert root["session_id"] == "exp-1"
    assert "session_name" not in root
    assert root["reference_example_id"] == EXAMPLE_ID
    assert root["inputs"] == {"q": "2+2"}
    assert root["start_time"] == "2026-10-29T01:00:00.000000Z"
    assert root["extra"]["metadata"] == {"orrery_target_job_id": "target-job", "repetition": 2}
    assert batch["post"][1]["name"] == "fake/model"
    [end] = batch["patch"]
    assert end["outputs"] == {"output": "4"}
    assert "error" not in end


async def test_a_target_without_options_uses_the_default_limit_only() -> None:
    llm = ChatLLM("4")
    target = {
        "kind": "chat_completion",
        "model": "m",
        "messages": [{"role": "user", "content": "x"}],
    }
    await run_target(TargetApi(), llm, target_job(target))
    assert llm.calls[0][1] == {
        "max_tokens": 1024,
        "temperature": None,
        "response_format": None,
    }


async def test_only_chat_targets_run() -> None:
    with pytest.raises(FatalError) as raised:
        await run_target(TargetApi(), ChatLLM(), target_job({**TARGET, "kind": "other"}))
    assert str(raised.value) == "this worker does not run this experiment target kind"


async def test_a_target_without_a_first_lease_starts_now() -> None:
    api = TargetApi()
    job = target_job(TARGET, first_leased_at=None)
    await run_target(api, ChatLLM(), job)
    assert api.batches[0]["post"][0]["start_time"] != "2026-10-29T01:00:00.000000Z"


async def test_a_missing_example_is_fatal_with_its_public_reason() -> None:
    with pytest.raises(FatalError) as raised:
        await run_target(TargetApi(status=404), ChatLLM(), target_job(TARGET))
    assert str(raised.value) == "reading the example: not found"
    assert raised.value.__cause__ is None


async def test_an_error_template_is_recorded_on_the_run_and_returned() -> None:
    api = TargetApi()
    target = {**TARGET, "messages": [{"role": "user", "content": "{{outputs.x}}"}]}
    result = await run_target(api, ChatLLM(), target_job(target))
    expected = "The template variable {{outputs.x}} has no value for this run."
    assert result == {"run_id": RUN, "error": expected}
    [end] = api.batches[0]["patch"]
    assert end["error"] == expected
    assert "outputs" not in end


async def test_a_provider_refusal_is_recorded_as_the_target_error() -> None:
    class Refusing:
        async def chat(self, messages: Any, **options: Any) -> ChatResult:
            raise ProviderRefusedError("the provider said no")

    api = TargetApi()
    result = await run_target(api, Refusing(), target_job(TARGET))
    assert result == {"run_id": RUN, "error": "the provider said no"}
    assert api.batches[0]["patch"][0]["error"] == "the provider said no"


async def test_transient_failures_leave_no_event_behind() -> None:
    class Busy:
        async def chat(self, messages: Any, **options: Any) -> ChatResult:
            raise RetryableError("slow")

    api = TargetApi()
    with pytest.raises(RetryableError):
        await run_target(api, Busy(), target_job(TARGET))
    assert api.batches == []


async def test_the_prompt_budget_covers_all_messages_together() -> None:
    assert MAX_PROMPT_BYTES == 512 * 1024
    half = "x" * (MAX_PROMPT_BYTES // 2)
    fits = {**TARGET, "messages": [{"role": "user", "content": half}] * 2}
    await run_target(TargetApi(), ChatLLM(), target_job(fits))
    too_much = {**TARGET, "messages": [{"role": "user", "content": half + "x"}] * 2}
    api = TargetApi()
    result = await run_target(api, ChatLLM(), target_job(too_much))
    assert result["error"] == "The rendered prompt exceeds its byte limit."


async def test_an_example_without_metadata_renders_with_an_empty_one() -> None:
    api = TargetApi()

    def bare(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/langsmith/runs/batch":
            return api(request)
        return httpx.Response(200, json={"id": EXAMPLE_ID, "inputs": {"q": 1}})

    client = httpx.AsyncClient(base_url=f"{URL}/api/v1", transport=httpx.MockTransport(bare))
    target = {**TARGET, "messages": [{"role": "user", "content": "{{metadata}}"}]}
    llm = ChatLLM()
    async with client:
        await run_experiment_target(
            JobContext(job=target_job(target), llm=llm, api=client, url=URL)
        )
    assert llm.calls[0][0][0]["content"] == "{}"


# --- evaluate_run ----------------------------------------------------


@pytest.fixture
def evaluate_logs() -> Iterator[list[logging.LogRecord]]:
    kept: list[logging.LogRecord] = []

    class Keep(logging.Handler):
        def emit(self, record: logging.LogRecord) -> None:
            kept.append(record)

    keep = Keep()
    logger = logging.getLogger("orrery_worker")
    previous = logger.level
    logger.addHandler(keep)
    logger.setLevel(logging.INFO)
    yield kept
    logger.removeHandler(keep)
    logger.setLevel(previous)


def api_of(*responses: httpx.Response) -> JobApi:
    queue = list(responses)
    client = httpx.AsyncClient(
        base_url="http://o/api/v1",
        transport=httpx.MockTransport(lambda _request: queue.pop(0)),
    )
    return JobApi(client, "http://o")


async def test_a_stored_evaluator_is_read_with_its_fields_converted() -> None:
    revision = {
        "evaluator_id": 11,
        "revision": 2,
        "name": 5,
        "kind": "llm_judge",
        "config": {"model": "m"},
        "feedback_keys": ["a", 3],
    }
    evaluator = await evaluate_module._evaluator(
        api_of(httpx.Response(200, json=revision)), {"id": 11, "revision": "2"}
    )
    assert evaluator == evaluate_module.Evaluator(
        id="11",
        revision=2,
        name="5",
        kind="llm_judge",
        config={"model": "m"},
        feedback_keys=["a", "3"],
    )


async def test_a_definition_is_read_without_asking_orrery() -> None:
    definition = {
        "name": 3,
        "kind": "code",
        "config_json": '{"source": "x"}',
        "feedback_keys": [1],
    }
    evaluator = await evaluate_module._evaluator(api_of(), {"definition": definition})
    assert evaluator == evaluate_module.Evaluator(
        id=None,
        revision=None,
        name="3",
        kind="code",
        config={"source": "x"},
        feedback_keys=["1"],
    )


def test_the_context_has_only_roots_with_values() -> None:
    assert evaluate_module._context({"metadata": {"a": 1}}, None) == {"metadata": {"a": 1}}
    assert evaluate_module._context({}, None) == {"metadata": {}}
    full = {"metadata": {}, "inputs": 1, "outputs": 2}
    assert evaluate_module._context(full, {"outputs": 3}) == {
        "metadata": {},
        "inputs": 1,
        "outputs": 2,
        "reference_outputs": 3,
    }
    assert evaluate_module._context({"inputs": 0, "outputs": 0}, {"outputs": 0}) == {
        "metadata": {},
        "inputs": 0,
        "outputs": 0,
        "reference_outputs": 0,
    }
    assert evaluate_module._context({"inputs": None}, {"other": 1}) == {"metadata": {}}


def test_a_feedback_body_says_everything_for_a_rule() -> None:
    evaluator = evaluate_module.Evaluator(
        id="e", revision=1, name="n", kind="code", config={}, feedback_keys=["k"]
    )
    body = evaluate_module._feedback_body(
        FeedbackResult(key="k", score=0.5, value="v", comment="c"),
        {"id": "r", "trace_id": "t", "project_id": "p"},
        "er",
        evaluator,
        {"rule_id": "ru", "experiment_id": "ex"},
        "job",
    )
    assert body == {
        "run_id": "r",
        "trace_id": "t",
        "project_id": "p",
        "key": "k",
        "source_run_id": "er",
        "score": 0.5,
        "value": "v",
        "comment": "c",
        "extra": {
            "evaluator": {"id": "e", "revision": 1, "name": "n"},
            "job_id": "job",
            "rule_id": "ru",
            "trigger": "rule",
            "experiment_id": "ex",
        },
    }


@pytest.mark.parametrize(
    ("payload", "trigger", "extra"),
    [
        ({"experiment_id": "ex"}, "runner", {"experiment_id": "ex"}),
        ({}, "manual", {}),
    ],
    ids=["runner", "manual"],
)
def test_a_feedback_body_names_its_trigger(
    payload: dict[str, Any], trigger: str, extra: dict[str, Any]
) -> None:
    evaluator = evaluate_module.Evaluator(
        id=None, revision=None, name="n", kind="code", config={}, feedback_keys=[]
    )
    body = evaluate_module._feedback_body(
        FeedbackResult(key="k", is_error=True),
        {"id": "r", "trace_id": "t", "project_id": "p"},
        "er",
        evaluator,
        payload,
        "job",
    )
    assert body["extra"] == {
        "evaluator": {"id": None, "revision": None, "name": "n"},
        "job_id": "job",
        "trigger": trigger,
        "error": True,
        **extra,
    }
    assert "score" not in body
    assert "value" not in body
    assert "comment" not in body


class SpyJudge:
    """Stands in for the sandbox of a code evaluator."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch, answer: Any) -> None:
        self.calls: list[tuple[Any, ...]] = []
        self.answer = answer
        monkeypatch.setattr(evaluate_module, "run_code", self.run_code)

    async def run_code(self, *args: Any, **kwargs: Any) -> Any:
        self.calls.append((args, kwargs))
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer


CODE: dict[str, Any] = {
    **JUDGE,
    "kind": "code",
    "config": {"source": "src"},
    "feedback_keys": ["k"],
}


async def test_a_code_evaluator_runs_with_default_limits(monkeypatch: pytest.MonkeyPatch) -> None:
    spy = SpyJudge(monkeypatch, {"key": "k", "score": 1})
    result = await run(Orrery(CODE), LLM(""), leased(example=None))
    assert result == {"feedback_ids": ["f-k"], "evaluator_run_id": EVALUATOR_RUN}
    [(args, kwargs)] = spy.calls
    assert args[0] == "src"
    assert args[1]["id"] == RUN
    assert args[2] is None
    assert kwargs == {"timeout_seconds": 30, "memory_mb": 512}


async def test_a_code_evaluator_runs_with_its_configured_limits(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spy = SpyJudge(monkeypatch, {"key": "k", "score": 1})
    config = {"source": "src", "timeout_seconds": 5, "memory_mb": 64}
    await run(Orrery({**CODE, "config": config}), LLM(""), leased())
    assert spy.calls[0][1] == {"timeout_seconds": 5, "memory_mb": 64}


async def test_an_evaluator_of_another_kind_is_fatal() -> None:
    orrery = Orrery({**JUDGE, "kind": "decision"})
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM(""), leased())
    assert str(raised.value) == "this worker does not run decision evaluators"


async def test_a_provider_refusal_of_a_judge_is_an_evaluator_error() -> None:
    orrery = Orrery()
    refused = ProviderRefusedError("the provider answered 400")
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("", refused), leased())
    assert str(raised.value) == "evaluator error: the provider refused the judge's request"
    [feedback] = orrery.feedback
    assert feedback["comment"] == "The provider refused: the provider answered 400"


async def test_an_error_outside_the_evaluation_fails_the_job_with_its_reason() -> None:
    job = leased(evaluator={"id": "gone", "revision": 1})

    class Gone(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path.startswith("/api/v1/evaluators/"):
                return httpx.Response(404, json={"error": {"code": "not_found"}})
            return super().handle(request)

    with pytest.raises(FatalError) as raised:
        await run(Gone(), LLM(""), job)
    assert str(raised.value) == "evaluator error: reading the evaluator: not found"
    assert raised.value.__cause__ is None


async def test_an_unusable_credential_has_its_public_reason() -> None:
    orrery = Orrery()
    refused = CredentialUnusableError("the LLM proxy answered 422 (unprocessable)")
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("", refused), leased())
    assert str(raised.value) == "evaluator error: the provider credential is unusable"


async def test_a_judges_template_sees_the_reference_outputs() -> None:
    class WithExample(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/v1/datasets/d/examples/x1":
                return httpx.Response(200, json={"id": "x1", "outputs": {"want": "4"}})
            return super().handle(request)

    config = {
        **JUDGE,
        "config": {
            **JUDGE["config"],
            "messages": [{"role": "user", "content": "{{reference_outputs.want}}"}],
        },
    }
    orrery = WithExample(config)
    llm = ChatLLM(ANSWER, "m")
    await run(orrery, llm, leased(example={"id": "x1", "dataset_id": "d", "version": 1}))
    assert llm.calls[0][0] == [{"role": "user", "content": "4"}]


async def test_a_success_reports_its_outcome_and_no_error() -> None:
    orrery = Orrery()
    await run(orrery, LLM(ANSWER), leased())
    batch = captured_batch(orrery)
    [end] = batch["patch"]
    assert end["outputs"]["outcome"] == "success"
    assert "error" not in end["outputs"]
    assert "error" not in batch["post"][-1]


async def test_the_attempt_run_starts_when_the_attempt_starts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    moment = datetime.datetime(2026, 11, 1, 0, 0, tzinfo=datetime.UTC)
    monkeypatch.setattr(evaluate_module, "now", lambda: moment)
    orrery = Orrery()
    await run(orrery, LLM(ANSWER), leased())
    attempt = captured_batch(orrery)["post"][-1]
    assert attempt["parent_run_id"] == EVALUATOR_RUN
    assert attempt["start_time"] == "2026-11-01T00:00:00.000000Z"
    assert attempt["dotted_order"].split(".")[-1].startswith("20261101T000000000000Z")


async def test_keys_not_returned_are_removed_by_the_jobs_deterministic_id(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    SpyJudge(monkeypatch, {"key": "kept", "score": 1})
    paths: list[str] = []

    class Removing(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.method == "DELETE":
                paths.append(request.url.path)
                return httpx.Response(204)
            return super().handle(request)

    await run(Removing({**CODE, "feedback_keys": ["kept", "absent"]}), LLM(""), leased())
    namespace = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")
    expected = uuid.uuid5(namespace, "rule:r1:run:x:evaluator:e1/absent")
    assert paths == [f"/api/v1/feedback/{expected}"]


def captured_batch(orrery: Orrery) -> dict[str, Any]:
    [batch] = orrery.batches
    return batch


async def test_a_trace_names_the_evaluator_and_describes_the_job() -> None:
    orrery = Orrery()
    job = leased(experiment_id="ex-1", attempt=1)
    await run(orrery, LLM(ANSWER), job)
    root = captured_batch(orrery)["post"][0]
    assert root["name"] == "correctness"
    assert root["start_time"] == "2026-10-29T01:02:03.456789Z"
    assert root["session_name"] == "evaluators"
    assert root["inputs"] == {"run_id": RUN, "trace_id": TRACE}
    assert root["extra"]["metadata"] == {
        "orrery_job_id": "job-1",
        "orrery_evaluator_id": "e1",
        "orrery_evaluator_revision": 2,
        "orrery_rule_id": "r1",
        "target_run_id": RUN,
        "experiment": "ex-1",
        "dry_run": False,
    }
    call = captured_batch(orrery)["post"][1]
    assert call["extra"]["invocation_params"]["model"] == "fake/model"
    assert captured_batch(orrery)["patch"][0]["outputs"]["results"][0]["key"] == "correct"


async def test_a_job_project_name_replaces_the_default() -> None:
    orrery = Orrery()
    await run(orrery, LLM(ANSWER), leased(evaluators_project="mine"))
    assert captured_batch(orrery)["post"][0]["session_name"] == "mine"


async def test_no_project_name_falls_back_to_evaluators() -> None:
    orrery = Orrery()
    await run(orrery, LLM(ANSWER), leased(evaluators_project=None))
    assert captured_batch(orrery)["post"][0]["session_name"] == "evaluators"


async def test_a_job_without_a_first_lease_starts_at_its_attempt(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    moment = datetime.datetime(2026, 11, 1, 0, 0, tzinfo=datetime.UTC)
    monkeypatch.setattr(evaluate_module, "now", lambda: moment)
    orrery = Orrery()
    job = LeasedJob(
        id="job-1",
        workspace_id="w",
        kind="evaluate_run",
        payload=leased().payload,
        attempt=1,
        max_attempts=5,
        idempotency_key="i",
        locked_until=None,
        job_key=JOB_KEY,
    )
    await run(orrery, LLM(ANSWER), job)
    assert captured_batch(orrery)["post"][0]["start_time"] == "2026-11-01T00:00:00.000000Z"


async def test_a_local_first_lease_time_is_recorded_in_utc() -> None:
    plus_three = datetime.timezone(datetime.timedelta(hours=3))
    orrery = Orrery()
    job = LeasedJob(
        id="job-1",
        workspace_id="w",
        kind="evaluate_run",
        payload=leased().payload,
        attempt=1,
        max_attempts=5,
        idempotency_key="i",
        locked_until=None,
        job_key=JOB_KEY,
        first_leased_at=datetime.datetime(2026, 10, 29, 3, 0, tzinfo=plus_three),
    )
    await run(orrery, LLM(ANSWER), job)
    root = captured_batch(orrery)["post"][0]
    assert root["start_time"] == "2026-10-29T00:00:00.000000Z"
    assert root["dotted_order"].startswith("20261029T000000000000Z")


async def test_a_code_evaluator_traces_without_a_model(monkeypatch: pytest.MonkeyPatch) -> None:
    SpyJudge(monkeypatch, {"key": "k", "score": 1})
    orrery = Orrery({**CODE, "config": {"source": "s", "model": "not-a-judge"}})
    await run(orrery, LLM(""), leased())
    assert len(captured_batch(orrery)["post"]) == 2


async def test_an_example_is_passed_on_and_named_in_the_trace(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spy = SpyJudge(monkeypatch, {"key": "k", "score": 1})

    class WithExample(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/v1/datasets/d/examples/x1":
                assert request.url.params["version"] == "4"
                return httpx.Response(200, json={"id": "x1", "outputs": {"a": 1}})
            return super().handle(request)

    orrery = WithExample(CODE)
    await run(
        orrery,
        LLM(""),
        leased(example={"id": "x1", "dataset_id": "d", "version": 4}),
    )
    args = spy.calls[0][0]
    assert args[2]["id"] == "x1"
    root = captured_batch(orrery)["post"][0]
    assert root["inputs"] == {"run_id": RUN, "trace_id": TRACE, "example_id": "x1"}
    assert root["extra"]["metadata"]["reference_example_id"] == "x1"


async def test_a_string_example_reference_is_ignored(monkeypatch: pytest.MonkeyPatch) -> None:
    spy = SpyJudge(monkeypatch, {"key": "k", "score": 1})
    orrery = Orrery(CODE)
    await run(orrery, LLM(""), leased(example="x1"))
    assert spy.calls[0][0][2] is None


async def test_a_transient_failure_on_a_dry_run_is_retried_without_feedback() -> None:
    orrery = Orrery()
    busy = RetryableError("rate limited")
    with pytest.raises(RetryableError):
        await run(orrery, LLM("", busy), leased(attempt=5, dry_run=True))
    assert orrery.feedback == []


async def test_the_last_attempt_turns_a_transient_failure_into_error_feedback() -> None:
    orrery = Orrery()
    busy = RetryableError("rate limited")
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("", busy), leased(attempt=5, max_attempts=5))
    assert str(raised.value) == "evaluator error: evaluator unavailable: rate limited"
    [feedback] = orrery.feedback
    assert feedback["comment"] == "rate limited"
    assert feedback["extra"]["error"] is True
    [end] = captured_batch(orrery)["patch"]
    assert end["outputs"]["error"] == "rate limited"


async def test_an_attempt_short_of_the_last_stays_retryable_and_writes_nothing() -> None:
    orrery = Orrery()
    busy = RetryableError("rate limited", 4.0)
    with pytest.raises(RetryableError) as raised:
        await run(orrery, LLM("", busy), leased(attempt=4, max_attempts=5))
    assert raised.value.retry_after == 4.0
    assert orrery.feedback == []
    assert captured_batch(orrery)["patch"][0]["outputs"]["error"] == "rate limited"


async def test_a_dry_run_returns_previews_even_for_evaluator_errors() -> None:
    orrery = Orrery()
    result = await run(orrery, LLM("not json"), leased(dry_run=True))
    assert result["feedback_ids"] == []
    assert result["evaluator_run_id"] == EVALUATOR_RUN
    assert [preview["is_error"] for preview in result["feedback"]] == [True]
    assert "not valid JSON" in result["feedback"][0]["comment"]
    assert orrery.feedback == []


async def test_a_dry_run_keeps_the_real_outputs() -> None:
    orrery = Orrery()
    result = await run(orrery, LLM(ANSWER), leased(dry_run=True))
    assert result["feedback"] == [
        {
            "key": "correct",
            "score": True,
            "value": None,
            "comment": "because",
            "is_error": False,
        }
    ]


async def test_an_evaluator_error_logs_its_public_reason(
    evaluate_logs: list[logging.LogRecord],
) -> None:
    orrery = Orrery()
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM("not json"), leased())
    assert str(raised.value) == "evaluator error: the judge's answer is not valid JSON"
    [record] = [r for r in evaluate_logs if r.getMessage() == "evaluator error"]
    assert record.levelno == logging.INFO
    assert record.__dict__["job_id"] == "job-1"
    assert record.__dict__["error"] == "the judge's answer is not valid JSON"
    assert record.__dict__["feedback"] == 1


async def test_keys_not_returned_are_removed_after_a_success(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    SpyJudge(monkeypatch, {"key": "kept", "score": 1})
    removed: list[str] = []

    class Removing(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.method == "DELETE":
                removed.append(request.url.params["key"])
                return httpx.Response(204)
            return super().handle(request)

    orrery = Removing({**CODE, "feedback_keys": ["kept", "absent"]})
    await run(orrery, LLM(""), leased())
    assert removed == ["absent"]


async def test_feedback_is_not_removed_when_the_evaluator_failed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    SpyJudge(monkeypatch, EvaluatorError("boom", "why"))
    removed: list[str] = []

    class Removing(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.method == "DELETE":
                removed.append(request.url.params["key"])
                return httpx.Response(204)
            return super().handle(request)

    orrery = Removing({**CODE, "feedback_keys": ["kept", "absent"]})
    with pytest.raises(FatalError):
        await run(orrery, LLM(""), leased())
    assert removed == []
    assert {entry["key"] for entry in orrery.feedback} == {"kept", "absent"}


class FirstFeedback(Orrery):
    """Answers the first feedback write with ``status``."""

    def __init__(self, status: int, evaluator: dict[str, Any] = JUDGE) -> None:
        super().__init__(evaluator)
        self.first_status = status

    def handle(self, request: httpx.Request) -> httpx.Response:
        if request.url.path == "/api/v1/feedback" and self.first_status:
            status, self.first_status = self.first_status, 0
            self.paths.append(request.url.path)
            self.feedback.append(json.loads(request.content))
            return httpx.Response(status, json={"error": {"code": "bad"}})
        return super().handle(request)


async def test_refused_feedback_becomes_error_feedback_and_a_traced_failure() -> None:
    orrery = FirstFeedback(400)
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM(ANSWER), leased())
    assert str(raised.value) == "evaluator error: orrery refused the evaluator's feedback"
    second = orrery.feedback[1]
    assert second["extra"]["error"] is True
    assert "bad" in second["comment"]
    assert captured_batch(orrery)["post"][-1]["error"] == second["comment"]


async def test_a_fatal_answer_to_feedback_is_treated_as_a_rejection_too() -> None:
    orrery = FirstFeedback(403)
    with pytest.raises(FatalError) as raised:
        await run(orrery, LLM(ANSWER), leased())
    assert str(raised.value) == "evaluator error: orrery refused the evaluator's feedback"
    second = orrery.feedback[1]
    assert second["comment"] == "orrery answered 403 (bad) to writing feedback"


async def test_a_lease_ended_while_writing_feedback_is_not_a_rejection() -> None:
    class Revoked(Orrery):
        def handle(self, request: httpx.Request) -> httpx.Response:
            if request.url.path == "/api/v1/feedback":
                return httpx.Response(401, json={"error": {"code": "x"}})
            return super().handle(request)

    orrery = Revoked()
    with pytest.raises(LeaseEndedError):
        await run(orrery, LLM(ANSWER), leased())
    # The outcome is still traced, as the error it was.
    assert "error" in captured_batch(orrery)["post"][-1]
    assert orrery.batches[0]["patch"][0]["outputs"]["outcome"] == "error"


async def test_a_transient_failure_writing_feedback_is_retried_and_traced() -> None:
    orrery = FirstFeedback(503)
    with pytest.raises(RetryableError):
        await run(orrery, LLM(ANSWER), leased())
    [end] = captured_batch(orrery)["patch"]
    assert end["outputs"]["outcome"] == "error"
    assert "503" in end["outputs"]["error"]


async def test_a_trace_without_results_has_no_output_section(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    SpyJudge(monkeypatch, RetryableError("busy"))
    orrery = Orrery(CODE)
    with pytest.raises(RetryableError):
        await run(orrery, LLM(""), leased(attempt=1))
    [end] = captured_batch(orrery)["patch"]
    assert "results" not in end["outputs"]
