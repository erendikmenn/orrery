"""The evaluator run tree: every field of the batch that reaches orrery, and
what the tracing wrapper records around a provider call."""

from __future__ import annotations

import datetime
import os
import time
import uuid
from collections.abc import Iterator
from typing import Any

import pytest

from orrery_worker import tracing
from orrery_worker.jobs import FatalError
from orrery_worker.llm import ChatResult, Usage
from orrery_worker.tracing import Call, EvaluatorTrace, TracingLLM, uuid7

pytestmark = pytest.mark.anyio

ROOT = "11111111-1111-7111-8111-111111111111"
ROOT_ORDER = "20261029T010203000000Z" + ROOT
STARTED = datetime.datetime(2026, 10, 29, 1, 2, 3, tzinfo=datetime.UTC)
CALL_STARTED = datetime.datetime(2026, 10, 29, 1, 2, 4, 5, tzinfo=datetime.UTC)
CALL_ENDED = datetime.datetime(2026, 10, 29, 1, 2, 5, tzinfo=datetime.UTC)
FINISHED = datetime.datetime(2026, 10, 29, 1, 2, 9, 123456, tzinfo=datetime.UTC)
ATTEMPT_ID = "99999999-9999-7999-8999-999999999999"


@pytest.fixture(autouse=True)
def fixed_clock(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(tracing, "now", lambda: FINISHED)
    monkeypatch.setattr(tracing, "uuid7", lambda: ATTEMPT_ID)


def trace(**overrides: Any) -> EvaluatorTrace:
    fields: dict[str, Any] = {
        "run_id": ROOT,
        "name": "judge",
        "started": STARTED,
        "project": "evaluators",
        "metadata": {"orrery_job_id": "job-1", "other": "ignored"},
        "inputs": {"run_id": "r"},
        "model": "fake/model",
        **overrides,
    }
    return EvaluatorTrace(**fields)


def result(content: str = "answer") -> ChatResult:
    return ChatResult(
        content=content,
        model="fake/model",
        usage=Usage(prompt_tokens=7, completion_tokens=5),
        raw={"choices": [{"message": {"content": content}}], "id": "chat-1"},
    )


def call(**overrides: Any) -> Call:
    fields: dict[str, Any] = {
        "run_id": "22222222-2222-7222-8222-222222222222",
        "started": CALL_STARTED,
        "ended": CALL_ENDED,
        "messages": [{"role": "user", "content": "hi"}],
        "params": {"max_tokens": 4},
        **overrides,
    }
    return Call(**fields)


def test_the_batch_of_a_plain_execution_is_exactly_the_tree() -> None:
    posts, patches = trace(calls=[call(result=result())]).batch({"results": []}, None)
    root = {
        "id": ROOT,
        "trace_id": ROOT,
        "dotted_order": ROOT_ORDER,
        "name": "judge",
        "run_type": "chain",
        "start_time": "2026-10-29T01:02:03.000000Z",
        "inputs": {"run_id": "r"},
        "extra": {"metadata": {"orrery_job_id": "job-1", "other": "ignored"}},
        "session_name": "evaluators",
    }
    child = {
        "id": "22222222-2222-7222-8222-222222222222",
        "trace_id": ROOT,
        "parent_run_id": ROOT,
        "dotted_order": ROOT_ORDER + ".20261029T010204000005Z22222222-2222-7222-8222-222222222222",
        "name": "fake/model",
        "run_type": "llm",
        "start_time": "2026-10-29T01:02:04.000005Z",
        "end_time": "2026-10-29T01:02:05.000000Z",
        "inputs": {"messages": [{"role": "user", "content": "hi"}]},
        "extra": {
            "metadata": {
                "ls_model_name": "fake/model",
                "ls_provider": "openai_compatible",
                "ls_model_type": "chat",
                "orrery_job_id": "job-1",
            },
            "invocation_params": {"model": "fake/model", "max_tokens": 4},
        },
        "session_name": "evaluators",
        "outputs": {
            "choices": [{"message": {"content": "answer"}}],
            "usage_metadata": {"input_tokens": 7, "output_tokens": 5, "total_tokens": 12},
        },
    }
    assert posts == [root, child]
    assert patches == [
        {
            "id": ROOT,
            "trace_id": ROOT,
            "dotted_order": ROOT_ORDER,
            "end_time": "2026-10-29T01:02:09.123456Z",
            "session_name": "evaluators",
            "extra": {"metadata": {"orrery_job_id": "job-1", "other": "ignored"}},
            "outputs": {"results": []},
        }
    ]


def test_a_project_id_replaces_the_project_name() -> None:
    posts, patches = trace(project_id="p1", calls=[call()]).batch(None, "x")
    for run in [*posts, *patches]:
        assert run["session_id"] == "p1"
        assert "session_name" not in run


def test_a_call_without_a_model_is_named_generically() -> None:
    posts, _ = trace(model=None, calls=[call()]).batch(None, None)
    assert posts[1]["name"] == "chat_completion"
    assert posts[1]["extra"]["metadata"]["ls_model_name"] is None
    assert posts[1]["extra"]["invocation_params"] == {"model": None, "max_tokens": 4}


def test_a_failed_call_keeps_its_error_and_has_no_outputs() -> None:
    posts, _ = trace(calls=[call(error="refused")]).batch(None, None)
    assert posts[1]["error"] == "refused"
    assert "outputs" not in posts[1]


def test_a_call_in_flight_has_neither_error_nor_outputs() -> None:
    posts, _ = trace(calls=[call()]).batch(None, None)
    assert "error" not in posts[1]
    assert "outputs" not in posts[1]


def test_a_target_job_id_reaches_the_call_metadata() -> None:
    posts, _ = trace(metadata={"orrery_target_job_id": "t1"}, calls=[call()]).batch(None, None)
    assert posts[1]["extra"]["metadata"]["orrery_target_job_id"] == "t1"
    assert "orrery_job_id" not in posts[1]["extra"]["metadata"]


def test_an_error_without_attempts_goes_on_the_root_update() -> None:
    _, [end] = trace().batch(None, "the reason")
    assert end["error"] == "the reason"
    assert "outputs" not in end


def test_outputs_and_error_stay_off_the_update_when_absent() -> None:
    _, [end] = trace().batch(None, None)
    assert "error" not in end
    assert "outputs" not in end


def test_a_successful_attempt_is_a_child_and_reports_its_outcome() -> None:
    posts, [end] = trace(attempt=2, attempt_started=CALL_STARTED).batch({"results": [1]}, None)
    [_, attempt] = posts
    assert attempt == {
        **posts[0],
        "id": ATTEMPT_ID,
        "parent_run_id": ROOT,
        "dotted_order": ROOT_ORDER + ".20261029T010204000005Z" + ATTEMPT_ID,
        "name": "judge attempt 2",
        "start_time": "2026-10-29T01:02:04.000005Z",
        "end_time": "2026-10-29T01:02:09.123456Z",
        "outputs": {"results": [1]},
    }
    assert "error" not in attempt
    assert end["outputs"] == {"results": [1], "outcome": "success"}
    assert "error" not in end


def test_an_attempt_error_is_history_and_the_root_keeps_its_latest_outcome() -> None:
    posts, [end] = trace(attempt=1).batch(None, "the reason")
    [_, attempt] = posts
    assert attempt["error"] == "the reason"
    assert "outputs" not in attempt
    # Without an explicit attempt start the attempt starts with the run.
    assert attempt["start_time"] == "2026-10-29T01:02:03.000000Z"
    assert end["outputs"] == {"outcome": "error", "error": "the reason"}
    assert "error" not in end


def test_outputs_and_an_error_keep_both_on_the_attempt_and_the_outcome() -> None:
    posts, [end] = trace(attempt=1).batch({"partial": True}, "boom")
    [_, attempt] = posts
    assert attempt["outputs"] == {"partial": True}
    assert attempt["error"] == "boom"
    assert end["outputs"] == {"partial": True, "outcome": "error", "error": "boom"}


def test_a_reference_example_is_on_every_run() -> None:
    posts, patches = trace(reference_example_id="x1", attempt=1, calls=[call()]).batch(None, None)
    assert len(posts) == 3
    for run in [*posts, *patches]:
        assert run["reference_example_id"] == "x1"


def test_no_reference_example_means_no_field() -> None:
    posts, patches = trace(calls=[call()]).batch(None, None)
    for run in [*posts, *patches]:
        assert "reference_example_id" not in run


@pytest.fixture
def tokyo_timezone(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    monkeypatch.setenv("TZ", "Asia/Tokyo")
    time.tzset()
    yield
    os.environ.pop("TZ", None)
    time.tzset()


def test_times_are_utc_whatever_the_local_zone_is(tokyo_timezone: None) -> None:
    assert time.tzname[0] == "JST"
    assert tracing._iso(STARTED) == "2026-10-29T01:02:03.000000Z"
    assert tracing._segment(STARTED, "id") == "20261029T010203000000Zid"


def test_times_are_utc_with_microseconds_and_order_segments_follow() -> None:
    plus_two = datetime.timezone(datetime.timedelta(hours=2))
    local = datetime.datetime(2026, 10, 29, 3, 2, 3, 7, tzinfo=plus_two)
    assert tracing._iso(local) == "2026-10-29T01:02:03.000007Z"
    assert tracing._segment(local, "id") == "20261029T010203000007Zid"


def test_now_is_timezone_aware_utc(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.undo()
    moment = tracing.now()
    assert moment.tzinfo == datetime.UTC


def test_uuid7_packs_the_clock_version_variant_and_random(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.undo()
    millis = 0x0123456789AB
    # The low random bits end in a 1 and the twelve-bit field does too.
    random = (0xABD << 62) | 0x2AAAAAAAAAAAAAAB
    monkeypatch.setattr(tracing.time, "time_ns", lambda: millis * 1_000_000 + 999_999)
    monkeypatch.setattr(tracing.uuid, "uuid4", lambda: uuid.UUID(int=random | (0xFF << 74)))
    value = uuid.UUID(uuid7()).int
    assert value >> 80 == millis
    assert (value >> 76) & 0xF == 0x7
    assert (value >> 64) & 0xFFF == 0xABD
    assert (value >> 62) & 0b11 == 0b10
    assert value & ((1 << 62) - 1) == 0x2AAAAAAAAAAAAAAB


def test_uuid7_keeps_only_the_low_48_bits_of_the_clock(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.undo()
    millis = (1 << 48) + 5
    monkeypatch.setattr(tracing.time, "time_ns", lambda: millis * 1_000_000)
    monkeypatch.setattr(tracing.uuid, "uuid4", lambda: uuid.UUID(int=0))
    assert uuid.UUID(uuid7()).int >> 80 == 5


def test_uuid7_is_time_ordered_and_valid(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.undo()
    first = uuid.UUID(uuid7())
    assert first.version == 7
    assert first.variant == uuid.RFC_4122


def test_a_call_starts_with_no_result_and_no_error() -> None:
    made = call()
    assert made.result is None
    assert made.error is None


class Inner:
    def __init__(self, error: Exception | None = None) -> None:
        self.error = error
        self.calls: list[tuple[list[dict[str, Any]], dict[str, Any]]] = []

    async def chat(self, messages: list[dict[str, Any]], **options: Any) -> ChatResult:
        self.calls.append((messages, options))
        if self.error is not None:
            raise self.error
        return result()


@pytest.mark.parametrize(
    ("kwargs", "params", "passed"),
    [
        ({}, {}, {}),
        ({"max_tokens": 0}, {"max_tokens": 0}, {"max_tokens": 0}),
        ({"temperature": 0.0}, {"temperature": 0.0}, {"temperature": 0.0}),
        (
            {"response_format": {"type": "json_object", "schema": 1}},
            {"response_format": {"type": "json_object"}},
            {"response_format": {"type": "json_object", "schema": 1}},
        ),
        ({"top_p": 0.1}, {"top_p": 0.1}, {"top_p": 0.1}),
        ({"seed": 0}, {"seed": 0}, {"seed": 0}),
        ({"stop": []}, {"stop": []}, {"stop": []}),
    ],
    ids=["none", "max_tokens", "temperature", "format", "top_p", "seed", "stop"],
)
async def test_a_recorded_call_keeps_its_parameters_and_passes_them_on(
    kwargs: dict[str, Any], params: dict[str, Any], passed: dict[str, Any]
) -> None:
    inner = Inner()
    run_trace = trace()
    messages = [{"role": "user", "content": "x"}]
    answer = await TracingLLM(inner, run_trace).chat(messages, **kwargs)
    [recorded] = run_trace.calls
    assert recorded.params == params
    assert recorded.messages is messages
    assert recorded.result is answer
    assert recorded.error is None
    assert recorded.started == FINISHED
    assert recorded.ended == FINISHED
    assert recorded.run_id == ATTEMPT_ID
    expected = {
        "max_tokens": None,
        "temperature": None,
        "response_format": None,
        **passed,
    }
    assert inner.calls == [(messages, expected)]


async def test_a_failed_call_records_the_job_error_and_reraises() -> None:
    inner = Inner(FatalError("the provider said no"))
    run_trace = trace()
    with pytest.raises(FatalError):
        await TracingLLM(inner, run_trace).chat([])
    [recorded] = run_trace.calls
    assert recorded.error == "the provider said no"
    assert recorded.result is None


async def test_another_exception_passes_through_unrecorded() -> None:
    inner = Inner(ValueError("oops"))
    run_trace = trace()
    with pytest.raises(ValueError, match="oops"):
        await TracingLLM(inner, run_trace).chat([])
    assert run_trace.calls[0].error is None


async def test_the_end_time_is_taken_after_the_call(monkeypatch: pytest.MonkeyPatch) -> None:
    times = iter(
        [
            datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC),
            datetime.datetime(2026, 1, 2, tzinfo=datetime.UTC),
            datetime.datetime(2026, 1, 3, tzinfo=datetime.UTC),
        ]
    )
    monkeypatch.setattr(tracing, "now", lambda: next(times))
    run_trace = trace()
    await TracingLLM(Inner(), run_trace).chat([])
    [recorded] = run_trace.calls
    assert recorded.started == datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC)
    assert recorded.ended == datetime.datetime(2026, 1, 3, tzinfo=datetime.UTC)
