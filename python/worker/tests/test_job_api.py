"""A job's own calls to orrery: the paths and parameters it reads with, and
how each answer maps to a job error."""

from __future__ import annotations

import json
import uuid

import httpx
import pytest

from orrery_worker import job_api
from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.job_api import MAX_PAYLOAD_BYTES, JobApi, _code, _retry_after, check, decode
from orrery_worker.jobs import FatalError, OrreryUnavailableError, RetryableError
from orrery_worker.llm import LeaseEndedError

pytestmark = pytest.mark.anyio

URL = "http://orrery"


class Answers:
    """Answers each request with the next canned response."""

    def __init__(self, *responses: httpx.Response) -> None:
        self.responses = list(responses)
        self.requests: list[httpx.Request] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        return self.responses.pop(0)

    def api(self) -> JobApi:
        client = httpx.AsyncClient(
            base_url=f"{URL}/api/v1",
            headers={"x-api-key": "key"},
            transport=httpx.MockTransport(self),
        )
        return JobApi(client, URL)


def down() -> JobApi:
    def refuse(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("no route")

    client = httpx.AsyncClient(base_url=f"{URL}/api/v1", transport=httpx.MockTransport(refuse))
    return JobApi(client, URL)


@pytest.mark.parametrize(
    ("value", "expected"),
    [(None, None), ("3", 3.0), ("1.5", 1.5), ("soon", None)],
)
def test_retry_after_is_seconds_or_nothing(value: str | None, expected: float | None) -> None:
    headers = {} if value is None else {"retry-after": value}
    assert _retry_after(httpx.Response(503, headers=headers)) == expected


@pytest.mark.parametrize(
    ("response", "code"),
    [
        (httpx.Response(400, json={"error": {"code": "gone"}}), "gone"),
        (httpx.Response(400, json={"error": {"code": 7}}), "7"),
        (httpx.Response(400, json={"error": {}}), "unknown"),
        (httpx.Response(400, json={"error": "text"}), "unknown"),
        (httpx.Response(400, json=[1]), "unknown"),
        (httpx.Response(400, text="<html>"), "unknown"),
    ],
    ids=["code", "numeric", "empty", "not-object", "body-list", "not-json"],
)
def test_the_error_code_is_read_or_unknown(response: httpx.Response, code: str) -> None:
    assert _code(response) == code


@pytest.mark.parametrize("status", [200, 202, 299])
def test_success_is_silent(status: int) -> None:
    assert check(httpx.Response(status), "reading") is None


@pytest.mark.parametrize(
    ("status", "error"),
    [
        (300, FatalError),
        (400, FatalError),
        (403, FatalError),
        (401, LeaseEndedError),
        (429, OrreryUnavailableError),
        (500, RetryableError),
        (503, OrreryUnavailableError),
    ],
)
def test_statuses_map_to_their_job_errors(status: int, error: type[Exception]) -> None:
    response = httpx.Response(status, json={"error": {"code": "c"}}, headers={"retry-after": "9"})
    with pytest.raises(error) as raised:
        check(response, "reading the run")
    assert type(raised.value) is error
    assert str(raised.value) == f"orrery answered {status} (c) to reading the run"
    if isinstance(raised.value, RetryableError):
        assert raised.value.retry_after == 9.0


def test_a_missing_resource_is_an_evaluator_error_naming_what_was_missing() -> None:
    with pytest.raises(EvaluatorError) as raised:
        check(httpx.Response(404, json={"error": {"code": "not_found"}}), "reading the example")
    assert raised.value.public == "reading the example: not found"
    assert raised.value.detail == "orrery found nothing for reading the example."


def test_decode_keeps_what_fits_a_float() -> None:
    assert decode(httpx.Response(200, json={"n": 1.5}), "reading") == {"n": 1.5}
    # An integer of any size is a Python integer, kept exactly.
    assert decode(httpx.Response(200, text="123456789012345678901234567890"), "r") == (
        123456789012345678901234567890
    )


def test_a_number_outside_a_float_fails_before_any_provider_call() -> None:
    with pytest.raises(EvaluatorError) as raised:
        decode(httpx.Response(200, text='{"x": 1e999}'), "reading the run")
    assert raised.value.public == "reading the run: it holds a number this worker cannot represent"
    assert raised.value.detail == (
        "While reading the run: a number is outside the range of a 64-bit float."
    )
    assert raised.value.__cause__ is None


def test_an_infinite_number_is_refused_with_a_reason() -> None:
    with pytest.raises(ValueError, match=r"^a number outside the range of a float$"):
        job_api._finite("1e999")
    assert job_api._finite("1.25") == 1.25


async def test_an_evaluator_revision_is_read_by_id_and_number() -> None:
    answers = Answers(httpx.Response(200, json={"evaluator_id": "e1"}))
    assert await answers.api().evaluator("e1", 3) == {"evaluator_id": "e1"}
    request = answers.requests[0]
    assert request.method == "GET"
    assert str(request.url) == f"{URL}/api/v1/evaluators/e1/revisions/3"


async def test_an_error_answer_while_reading_names_the_step() -> None:
    answers = Answers(httpx.Response(400, json={"error": {"code": "bad"}}))
    with pytest.raises(FatalError, match=r"^orrery answered 400 \(bad\) to reading the evaluator$"):
        await answers.api().evaluator("e1", 3)


async def test_an_unreachable_orrery_is_retryable_on_a_read() -> None:
    with pytest.raises(RetryableError) as raised:
        await down().evaluator("e1", 3)
    assert str(raised.value) == "orrery is unreachable (ConnectError)"
    assert raised.value.retry_after is None
    assert raised.value.__cause__ is None


async def test_a_non_float_number_in_a_read_fails_with_its_step() -> None:
    answers = Answers(httpx.Response(200, text='{"x": 1e999}'))
    with pytest.raises(EvaluatorError) as raised:
        await answers.api().evaluator("e1", 3)
    assert raised.value.public.startswith("reading the evaluator: ")


async def test_a_read_sends_no_empty_query_string() -> None:
    answers = Answers(httpx.Response(200, json={}))
    await answers.api().evaluator("e1", 3)
    assert answers.requests[0].url.query == b""


async def test_a_run_is_read_with_its_trace_id_and_mapped_field_by_field() -> None:
    detail = {
        "id": "r1",
        "trace_id": "t1",
        "name": "agent",
        "run_type": "chain",
        "status": "success",
        "inputs": {"offloaded": False, "value": {"q": 1}},
        "outputs": {"offloaded": False, "value": {"a": 2}},
        "error": {"offloaded": False, "value": "boom"},
        "extra": {"offloaded": False, "value": {"metadata": {"user": "u"}}},
        "tags": ["t"],
        "start_time": "2026-10-29T00:00:00Z",
        "end_time": "2026-10-29T00:00:01Z",
        "reference_example_id": "x1",
    }
    answers = Answers(httpx.Response(200, json=detail))
    run = await answers.api().run("r1", "t1")
    assert run == {
        "id": "r1",
        "trace_id": "t1",
        "name": "agent",
        "run_type": "chain",
        "status": "success",
        "inputs": {"q": 1},
        "outputs": {"a": 2},
        "error": "boom",
        "metadata": {"user": "u"},
        "tags": ["t"],
        "start_time": "2026-10-29T00:00:00Z",
        "end_time": "2026-10-29T00:00:01Z",
        "reference_example_id": "x1",
    }
    request = answers.requests[0]
    assert request.url.path == "/api/v1/runs/r1"
    assert request.url.params["trace_id"] == "t1"


async def test_a_sparse_run_has_empty_defaults() -> None:
    answers = Answers(httpx.Response(200, json={"id": "r2"}))
    run = await answers.api().run("r2", "t")
    assert run["metadata"] == {}
    assert run["tags"] == []
    assert run["inputs"] is None
    assert run["outputs"] is None
    assert run["error"] is None
    assert run["end_time"] is None
    assert run["reference_example_id"] is None


async def test_metadata_is_only_read_from_an_object_extra() -> None:
    answers = Answers(
        httpx.Response(200, json={"id": "r", "extra": {"offloaded": False, "value": "text"}})
    )
    assert (await answers.api().run("r", "t"))["metadata"] == {}
    answers = Answers(
        httpx.Response(
            200,
            json={"id": "r", "extra": {"offloaded": False, "value": {"metadata": "text"}}},
        )
    )
    assert (await answers.api().run("r", "t"))["metadata"] == {}


async def test_an_offloaded_field_is_fetched_whole_from_its_payload_path() -> None:
    answers = Answers(
        httpx.Response(
            200,
            json={"id": "r", "inputs": {"offloaded": True, "size_bytes": 10, "preview": "x"}},
        ),
        httpx.Response(200, json={"whole": True}),
    )
    run = await answers.api().run("r", "t")
    assert run["inputs"] == {"whole": True}
    request = answers.requests[1]
    assert request.url.path == "/api/v1/runs/r/payloads/inputs"
    assert request.url.params["trace_id"] == "t"


async def test_every_offloaded_field_is_fetched_with_its_trace_id() -> None:
    offloaded = {"offloaded": True, "size_bytes": 1, "preview": "p"}
    answers = Answers(
        httpx.Response(
            200,
            json={"id": "r", "extra": offloaded, "outputs": offloaded, "error": offloaded},
        ),
        httpx.Response(200, json={"metadata": {"m": 1}}),
        httpx.Response(200, json={"o": 1}),
        httpx.Response(200, json={"e": 1}),
    )
    run = await answers.api().run("r", "t")
    assert run["metadata"] == {"m": 1}
    assert run["outputs"] == {"o": 1}
    assert run["error"] == {"e": 1}
    assert [request.url.path.rsplit("/", 1)[-1] for request in answers.requests[1:]] == [
        "extra",
        "outputs",
        "error",
    ]
    assert [request.url.params["trace_id"] for request in answers.requests[1:]] == ["t"] * 3


async def test_reading_a_run_names_the_step_when_it_fails() -> None:
    answers = Answers(httpx.Response(400, json={"error": {"code": "bad"}}))
    with pytest.raises(FatalError, match=r"^orrery answered 400 \(bad\) to reading the run$"):
        await answers.api().run("r", "t")


async def test_a_payload_fetch_that_fails_names_the_field() -> None:
    answers = Answers(
        httpx.Response(200, json={"id": "r", "inputs": {"offloaded": True}}),
        httpx.Response(400, json={"error": {"code": "bad"}}),
    )
    with pytest.raises(
        FatalError, match=r"^orrery answered 400 \(bad\) to reading the run's inputs$"
    ):
        await answers.api().run("r", "t")


async def test_an_offloaded_field_without_a_size_is_fetched() -> None:
    answers = Answers(
        httpx.Response(200, json={"id": "r", "outputs": {"offloaded": True}}),
        httpx.Response(200, json=[1]),
    )
    assert (await answers.api().run("r", "t"))["outputs"] == [1]


async def test_a_field_at_the_limit_is_fetched() -> None:
    answers = Answers(
        httpx.Response(
            200, json={"id": "r", "inputs": {"offloaded": True, "size_bytes": MAX_PAYLOAD_BYTES}}
        ),
        httpx.Response(200, json={}),
    )
    assert (await answers.api().run("r", "t"))["inputs"] == {}
    assert len(answers.requests) == 2


async def test_an_offloaded_field_past_the_limit_is_an_evaluator_error() -> None:
    size = MAX_PAYLOAD_BYTES + 1
    answers = Answers(
        httpx.Response(200, json={"id": "r", "inputs": {"offloaded": True, "size_bytes": size}})
    )
    with pytest.raises(EvaluatorError) as raised:
        await answers.api().run("r", "t")
    assert raised.value.public == "the run's inputs is too large to evaluate"
    assert raised.value.detail == f"The run's inputs ({size} bytes) is larger than 16 MiB."
    assert len(answers.requests) == 1


def test_the_payload_limit_is_sixteen_mebibytes() -> None:
    assert MAX_PAYLOAD_BYTES == 16 * 1024 * 1024


async def test_an_example_is_read_at_its_version() -> None:
    answers = Answers(
        httpx.Response(
            200,
            json={
                "id": "x",
                "dataset_id": "d",
                "inputs": {"q": 1},
                "outputs": {"a": 1},
                "metadata": {"m": 1},
            },
        )
    )
    example = await answers.api().example("d", "x", 4)
    assert example == {
        "id": "x",
        "dataset_id": "d",
        "inputs": {"q": 1},
        "outputs": {"a": 1},
        "metadata": {"m": 1},
    }
    request = answers.requests[0]
    assert request.url.path == "/api/v1/datasets/d/examples/x"
    assert request.url.params["version"] == "4"


async def test_an_example_at_the_latest_version_sends_none() -> None:
    answers = Answers(httpx.Response(200, json={"id": "x"}))
    example = await answers.api().example("d", "x", None)
    assert example == {
        "id": "x",
        "dataset_id": None,
        "inputs": {},
        "outputs": None,
        "metadata": {},
    }
    assert "version" not in answers.requests[0].url.params


async def test_a_missing_example_is_an_evaluator_error_about_the_example() -> None:
    answers = Answers(httpx.Response(404, json={"error": {"code": "not_found"}}))
    with pytest.raises(EvaluatorError) as raised:
        await answers.api().example("d", "x", None)
    assert raised.value.public == "reading the example: not found"


async def test_an_ingest_is_a_langsmith_batch_outside_the_api_prefix() -> None:
    answers = Answers(httpx.Response(202, json={}))
    await answers.api().ingest([{"id": "p"}], [{"id": "q"}])
    request = answers.requests[0]
    assert str(request.url) == f"{URL}/langsmith/runs/batch"
    assert request.method == "POST"
    assert json.loads(request.content) == {"post": [{"id": "p"}], "patch": [{"id": "q"}]}


async def test_an_unreachable_orrery_is_retryable_on_an_ingest() -> None:
    with pytest.raises(RetryableError) as raised:
        await down().ingest([], [])
    assert str(raised.value) == "orrery is unreachable (ConnectError)"
    assert raised.value.__cause__ is None


async def test_an_ingest_error_names_the_step() -> None:
    answers = Answers(httpx.Response(503, json={"error": {"code": "x"}}))
    with pytest.raises(
        RetryableError, match=r"^orrery answered 503 \(x\) to ingesting the evaluator run$"
    ):
        await answers.api().ingest([], [])


async def test_feedback_is_posted_and_returns_its_id() -> None:
    answers = Answers(httpx.Response(201, json={"id": 42}))
    assert await answers.api().feedback({"key": "k"}) == "42"
    request = answers.requests[0]
    assert str(request.url) == f"{URL}/api/v1/feedback"
    assert request.method == "POST"
    assert json.loads(request.content) == {"key": "k"}


async def test_refused_feedback_is_an_evaluator_error_quoting_only_the_code() -> None:
    answers = Answers(httpx.Response(400, json={"error": {"code": "wrong_type"}}))
    with pytest.raises(EvaluatorError) as raised:
        await answers.api().feedback({"key": "k"})
    assert raised.value.public == "orrery refused the evaluator's feedback"
    assert raised.value.detail == (
        "orrery refused the feedback (it does not fit the key's feedback config): wrong_type"
    )


async def test_other_feedback_failures_name_the_step() -> None:
    answers = Answers(httpx.Response(409, json={"error": {"code": "x"}}))
    with pytest.raises(FatalError, match=r"^orrery answered 409 \(x\) to writing feedback$"):
        await answers.api().feedback({"key": "k"})


async def test_an_unreachable_orrery_is_retryable_on_feedback() -> None:
    with pytest.raises(RetryableError) as raised:
        await down().feedback({})
    assert str(raised.value) == "orrery is unreachable (ConnectError)"
    assert raised.value.__cause__ is None


def superseded(idempotency_key: str, key: str) -> uuid.UUID:
    namespace = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")
    return uuid.uuid5(namespace, f"{idempotency_key}/{key}")


async def test_removing_feedback_targets_the_deterministic_id_with_its_key() -> None:
    answers = Answers(httpx.Response(200, json={}))
    await answers.api().remove_feedback("idem-1", "accuracy")
    request = answers.requests[0]
    assert request.method == "DELETE"
    assert request.url.path == f"/api/v1/feedback/{superseded('idem-1', 'accuracy')}"
    assert request.url.params["key"] == "accuracy"


async def test_removing_feedback_that_is_gone_is_fine() -> None:
    answers = Answers(httpx.Response(404, json={"error": {"code": "not_found"}}))
    assert await answers.api().remove_feedback("i", "k") is None


async def test_a_failed_removal_names_the_step() -> None:
    answers = Answers(httpx.Response(500, json={"error": {"code": "x"}}))
    with pytest.raises(
        RetryableError, match=r"^orrery answered 500 \(x\) to removing superseded feedback$"
    ):
        await answers.api().remove_feedback("i", "k")


async def test_an_unreachable_orrery_is_retryable_on_a_removal() -> None:
    with pytest.raises(RetryableError) as raised:
        await down().remove_feedback("i", "k")
    assert str(raised.value) == "orrery is unreachable (ConnectError)"
    assert raised.value.__cause__ is None
