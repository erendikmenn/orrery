"""The worker API client on the wire: what each call sends, and how every
kind of answer maps to the errors the runtime tells apart."""

from __future__ import annotations

import datetime
import json
from typing import Any

import httpx
import pytest
from fake_orrery import TOKEN, job

from orrery_worker.client import (
    LeaseLost,
    TransientError,
    Unauthorized,
    WorkerApiError,
    WorkerClient,
    _error_code,
    _retry_after,
    raise_for,
)
from orrery_worker.jobs import LeasedJob

pytestmark = pytest.mark.anyio

API = "http://orrery/api/v1"


def answer(status: int, *, headers: dict[str, str] | None = None, **body: Any) -> httpx.Response:
    return httpx.Response(status, headers=headers, json=body)


def leased(attempt: int = 3) -> LeasedJob:
    return LeasedJob.from_json({**job("job-7"), "attempts": attempt})


class Recorder:
    """A worker API answering ``status``, keeping every request."""

    def __init__(
        self, status: int = 200, body: Any = None, headers: dict[str, str] | None = None
    ) -> None:
        self.status = status
        self.body = {} if body is None else body
        self.headers = headers
        self.requests: list[httpx.Request] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        return httpx.Response(self.status, json=self.body, headers=self.headers)

    @property
    def sent(self) -> dict[str, Any]:
        return dict(json.loads(self.requests[-1].content))

    @property
    def read_timeout(self) -> float:
        return float(self.requests[-1].extensions["timeout"]["read"])

    def client(self, **options: Any) -> WorkerClient:
        return WorkerClient(API, TOKEN, "w1", transport=httpx.MockTransport(self), **options)


@pytest.mark.parametrize(
    ("headers", "expected"),
    [
        ({}, None),
        ({"retry-after": "7"}, 7.0),
        ({"retry-after": "0.5"}, 0.5),
        ({"retry-after": "tomorrow"}, None),
    ],
)
def test_retry_after_is_a_number_of_seconds_or_nothing(
    headers: dict[str, str], expected: float | None
) -> None:
    assert _retry_after(httpx.Response(503, headers=headers)) == expected


@pytest.mark.parametrize(
    ("response", "code"),
    [
        (httpx.Response(400, json={"error": {"code": "invalid"}}), "invalid"),
        (httpx.Response(400, json={"error": {"code": 12}}), "12"),
        (httpx.Response(400, json={"error": {"message": "no code"}}), "unknown"),
        (httpx.Response(400, json={"error": "a string"}), "unknown"),
        (httpx.Response(400, json=["error"]), "unknown"),
        (httpx.Response(400, text="not json"), "unknown"),
    ],
    ids=["code", "numeric", "no-code", "error-not-object", "body-not-object", "not-json"],
)
def test_the_error_code_comes_from_the_body_or_is_unknown(
    response: httpx.Response, code: str
) -> None:
    assert _error_code(response) == code


@pytest.mark.parametrize("status", [200, 201, 204, 299])
def test_a_2xx_answer_raises_nothing(status: int) -> None:
    assert raise_for(httpx.Response(status)) is None


@pytest.mark.parametrize(
    ("status", "error", "retry_after"),
    [
        (401, Unauthorized, None),
        (409, LeaseLost, None),
        (429, TransientError, 4.0),
        (500, TransientError, 4.0),
        (502, TransientError, 4.0),
        (503, TransientError, 4.0),
        (504, TransientError, 4.0),
        (599, TransientError, 4.0),
        (300, WorkerApiError, None),
        (400, WorkerApiError, None),
        (403, WorkerApiError, None),
        (404, WorkerApiError, None),
        (499, WorkerApiError, None),
    ],
)
def test_each_status_is_the_error_it_stands_for(
    status: int, error: type[WorkerApiError], retry_after: float | None
) -> None:
    response = httpx.Response(
        status, json={"error": {"code": "busy"}}, headers={"retry-after": "4"}
    )
    with pytest.raises(WorkerApiError) as raised:
        raise_for(response)
    assert type(raised.value) is error
    assert str(raised.value) == f"the worker API answered {status} (busy)"
    if isinstance(raised.value, TransientError):
        assert raised.value.retry_after == retry_after


def test_a_transient_error_defaults_to_no_retry_after() -> None:
    error = TransientError("slow")
    assert str(error) == "slow"
    assert error.retry_after is None


async def test_the_client_sends_its_token_to_the_jobs_path_with_its_timeout() -> None:
    orrery = Recorder(body={"status": "succeeded"})
    client = orrery.client(timeout=12.5)
    await client.complete(leased(), {"ok": True})
    request = orrery.requests[0]
    assert str(request.url) == f"{API}/worker/jobs/job-7/complete"
    assert request.method == "POST"
    assert request.headers["authorization"] == f"Bearer {TOKEN}"
    assert orrery.read_timeout == 12.5
    await client.aclose()
    assert client._http.is_closed


def test_a_client_defaults_to_thirty_seconds() -> None:
    client = Recorder().client()
    assert client._timeout == 30.0
    assert client._http.timeout == httpx.Timeout(30.0)
    assert client._http.base_url == httpx.URL(f"{API}/worker/jobs/")


async def test_the_default_timeout_applies_to_a_call() -> None:
    orrery = Recorder(body={"locked_until": "2026-10-29T00:02:00+00:00"})
    await orrery.client().heartbeat(leased(), 60)
    assert orrery.read_timeout == 30.0


async def test_a_lease_asks_for_its_kinds_and_waits_the_long_poll_on_top() -> None:
    orrery = Recorder(body={"jobs": [job("a"), job("b")]})
    jobs = await orrery.client(timeout=10.0).lease(["k1", "k2"], 2, 20, 90)
    assert [j.id for j in jobs] == ["a", "b"]
    assert orrery.sent == {
        "worker_id": "w1",
        "kinds": ["k1", "k2"],
        "max_jobs": 2,
        "wait_seconds": 20,
        "lease_seconds": 90,
    }
    assert str(orrery.requests[0].url) == f"{API}/worker/jobs/lease"
    assert orrery.read_timeout == 30.0


async def test_a_heartbeat_is_fenced_and_returns_the_new_expiry() -> None:
    orrery = Recorder(body={"locked_until": "2026-10-29T00:02:00.000000Z"})
    expiry = await orrery.client().heartbeat(leased(attempt=4), 45)
    assert expiry == datetime.datetime(2026, 10, 29, 0, 2, tzinfo=datetime.UTC)
    assert orrery.sent == {"worker_id": "w1", "attempt": 4, "extend_seconds": 45}
    assert str(orrery.requests[0].url) == f"{API}/worker/jobs/job-7/heartbeat"
    assert orrery.read_timeout == 30.0


async def test_a_completion_is_fenced_and_carries_the_result() -> None:
    orrery = Recorder()
    await orrery.client().complete(leased(attempt=2), {"answer": 1})
    assert orrery.sent == {"worker_id": "w1", "attempt": 2, "result": {"answer": 1}}
    assert orrery.read_timeout == 30.0


async def test_a_failure_is_fenced_and_says_if_it_may_be_retried() -> None:
    orrery = Recorder()
    await orrery.client().fail(leased(attempt=2), "the reason", False)
    assert orrery.sent == {
        "worker_id": "w1",
        "attempt": 2,
        "error": "the reason",
        "retryable": False,
    }
    assert str(orrery.requests[0].url) == f"{API}/worker/jobs/job-7/fail"
    assert orrery.read_timeout == 30.0


async def test_a_failure_without_text_still_says_something() -> None:
    orrery = Recorder()
    await orrery.client().fail(leased(), "", True)
    assert orrery.sent["error"] == "the job failed"
    assert orrery.sent["retryable"] is True


async def test_a_failure_keeps_at_most_2048_characters() -> None:
    orrery = Recorder()
    await orrery.client().fail(leased(), "x" * 2048 + "y", True)
    assert orrery.sent["error"] == "x" * 2048


@pytest.mark.parametrize(
    ("retry_after", "seconds"),
    [(0.4, 0), (-5.0, 0), (7.6, 8), (3600.0, 3600), (3600.4, 3600), (99999.0, 3600)],
)
async def test_a_failure_clamps_its_retry_delay(retry_after: float, seconds: int) -> None:
    orrery = Recorder()
    await orrery.client().fail(leased(), "e", True, retry_after)
    assert orrery.sent["retry_after_seconds"] == seconds


async def test_an_unreachable_api_is_transient_and_names_the_failure() -> None:
    def refuse(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectTimeout("no route")

    client = WorkerClient(API, TOKEN, "w1", transport=httpx.MockTransport(refuse))
    with pytest.raises(TransientError) as raised:
        await client.complete(leased(), {})
    assert str(raised.value) == "the worker API is unreachable (ConnectTimeout)"
    assert raised.value.retry_after is None
    assert raised.value.__cause__ is None


async def test_answers_map_to_errors_on_every_call() -> None:
    orrery = Recorder(status=409, body={"error": {"code": "conflict"}})
    with pytest.raises(LeaseLost, match=r"409 \(conflict\)"):
        await orrery.client().fail(leased(), "e", True)
    assert len(orrery.requests) == 1


async def test_a_transient_status_carries_retry_after() -> None:
    orrery = Recorder(status=503, headers={"retry-after": "11"})
    with pytest.raises(TransientError) as raised:
        await orrery.client().lease(["k"], 1, 0, 60)
    assert raised.value.retry_after == 11.0
