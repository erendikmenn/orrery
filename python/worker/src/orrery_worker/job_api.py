"""A leased job's own calls to orrery, with its job key (ADR 0014): read
the evaluator revision, the run and the reference example its grants
name, ingest its evaluator run tree, write its feedback.

Errors map to job errors: 503, 429 and no answer at all mean orrery itself
could not answer (``OrreryUnavailableError``, which consumes no attempt;
ADR 0039), other 5xx are retryable (honoring ``Retry-After``), 401 means
the lease ended, 404 means what the job names is gone (an evaluator error),
other statuses are fatal. Messages hold the status and the server's error
code, never a body.
"""

from __future__ import annotations

import json
import math
import uuid
from typing import Any

import httpx

from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.jobs import FatalError, OrreryUnavailableError, RetryableError
from orrery_worker.llm import LeaseEndedError

#: The largest payload field read for an evaluation (an offloaded one is
#: fetched whole).
MAX_PAYLOAD_BYTES = 16 * 1024 * 1024


def _retry_after(response: httpx.Response) -> float | None:
    value = response.headers.get("retry-after")
    try:
        return float(value) if value is not None else None
    except ValueError:
        return None


def _code(response: httpx.Response) -> str:
    try:
        body = response.json()
    except ValueError:
        return "unknown"
    error = body.get("error") if isinstance(body, dict) else None
    if isinstance(error, dict):
        return str(error.get("code", "unknown"))
    return "unknown"


def check(response: httpx.Response, what: str) -> None:
    """Raises the job error a non-2xx answer to ``what`` stands for."""
    status = response.status_code
    if status < 300:
        return
    message = f"orrery answered {status} ({_code(response)}) to {what}"
    if status == 401:
        raise LeaseEndedError(message)
    if status in (429, 503):
        raise OrreryUnavailableError(message, _retry_after(response))
    if status >= 500:
        raise RetryableError(message, _retry_after(response))
    if status == 404:
        raise EvaluatorError(f"{what}: not found", f"orrery found nothing for {what}.")
    raise FatalError(message)


def _finite(token: str) -> float:
    value = float(token)
    if math.isinf(value):
        raise ValueError("a number outside the range of a float")
    return value


def decode(response: httpx.Response, what: str) -> Any:
    """The JSON of an answer. orrery keeps number tokens exactly, so it can
    hold numbers that Python's floats and integer parsing cannot, and such a
    value can never be sent on: it fails here, the same on every attempt,
    before any provider call."""
    try:
        return json.loads(response.content, parse_float=_finite)
    except ValueError:
        raise EvaluatorError(
            f"{what}: it holds a number this worker cannot represent",
            f"While {what}: a number is outside the range of a 64-bit float.",
        ) from None


class JobApi:
    """orrery's API with a job's key (``api``: its client, base URL
    ``<orrery>/api/v1``; ``url``: orrery's base URL)."""

    def __init__(self, api: httpx.AsyncClient, url: str) -> None:
        self._api = api
        self._url = url

    async def _get(self, path: str, what: str, **params: Any) -> Any:
        try:
            response = await self._api.get(path, params=params or None)
        except httpx.TransportError as error:
            raise OrreryUnavailableError(
                f"orrery is unreachable ({type(error).__name__})"
            ) from None
        check(response, what)
        return decode(response, what)

    async def evaluator(self, evaluator_id: str, revision: int) -> dict[str, Any]:
        """The evaluator revision (``EvaluatorRevision``)."""
        return dict(
            await self._get(
                f"/evaluators/{evaluator_id}/revisions/{revision}", "reading the evaluator"
            )
        )

    async def _payload(self, run: dict[str, Any], field: str, trace_id: str) -> Any:
        value = run.get(field)
        if not isinstance(value, dict):
            return None
        if not value.get("offloaded"):
            return value.get("value")
        size = value.get("size_bytes") or 0
        if size > MAX_PAYLOAD_BYTES:
            raise EvaluatorError(
                f"the run's {field} is too large to evaluate",
                f"The run's {field} ({size} bytes) is larger than "
                f"{MAX_PAYLOAD_BYTES // (1024 * 1024)} MiB.",
            )
        return await self._get(
            f"/runs/{run['id']}/payloads/{field}", f"reading the run's {field}", trace_id=trace_id
        )

    async def run(self, run_id: str, trace_id: str) -> dict[str, Any]:
        """The run as evaluators see it: ``id``, ``trace_id``, ``name``,
        ``run_type``, ``status``, ``inputs``, ``outputs``, ``error``,
        ``metadata``, ``tags``, ``start_time``, ``end_time``,
        ``reference_example_id``."""
        detail = await self._get(f"/runs/{run_id}", "reading the run", trace_id=trace_id)
        extra = await self._payload(detail, "extra", trace_id)
        metadata = extra.get("metadata") if isinstance(extra, dict) else None
        return {
            "id": detail.get("id"),
            "trace_id": detail.get("trace_id"),
            "name": detail.get("name"),
            "run_type": detail.get("run_type"),
            "status": detail.get("status"),
            "inputs": await self._payload(detail, "inputs", trace_id),
            "outputs": await self._payload(detail, "outputs", trace_id),
            "error": await self._payload(detail, "error", trace_id),
            "metadata": metadata if isinstance(metadata, dict) else {},
            "tags": detail.get("tags") or [],
            "start_time": detail.get("start_time"),
            "end_time": detail.get("end_time"),
            "reference_example_id": detail.get("reference_example_id"),
        }

    async def example(
        self, dataset_id: str, example_id: str, version: int | None
    ) -> dict[str, Any]:
        """The reference example as evaluators see it: ``id``,
        ``dataset_id``, ``inputs``, ``outputs``, ``metadata``."""
        params = {"version": version} if version else {}
        example = await self._get(
            f"/datasets/{dataset_id}/examples/{example_id}", "reading the example", **params
        )
        return {
            "id": example.get("id"),
            "dataset_id": example.get("dataset_id"),
            "inputs": example.get("inputs") or {},
            "outputs": example.get("outputs"),
            "metadata": example.get("metadata") or {},
        }

    async def ingest(self, posts: list[dict[str, Any]], patches: list[dict[str, Any]]) -> None:
        """Ingests run creates and updates (LangSmith ``POST /runs/batch``)."""
        try:
            response = await self._api.post(
                f"{self._url}/langsmith/runs/batch", json={"post": posts, "patch": patches}
            )
        except httpx.TransportError as error:
            raise OrreryUnavailableError(
                f"orrery is unreachable ({type(error).__name__})"
            ) from None
        check(response, "ingesting the evaluator run")

    async def feedback(self, body: dict[str, Any]) -> str:
        """Writes one feedback entry (its id defaults to the job's
        deterministic one); returns its id."""
        try:
            response = await self._api.post("/feedback", json=body)
        except httpx.TransportError as error:
            raise OrreryUnavailableError(
                f"orrery is unreachable ({type(error).__name__})"
            ) from None
        if response.status_code == 400:
            raise EvaluatorError(
                "orrery refused the evaluator's feedback",
                "orrery refused the feedback (it does not fit the key's feedback config): "
                + _code(response),
            )
        check(response, "writing feedback")
        return str(response.json()["id"])

    async def remove_feedback(self, idempotency_key: str, key: str) -> None:
        """Remove this job's output for an unreturned key, idempotently."""
        namespace = uuid.UUID("6b1d3c6e-6f72-7265-7279-2d6665656462")
        feedback_id = uuid.uuid5(namespace, f"{idempotency_key}/{key}")
        try:
            response = await self._api.delete(f"/feedback/{feedback_id}", params={"key": key})
        except httpx.TransportError as error:
            raise OrreryUnavailableError(
                f"orrery is unreachable ({type(error).__name__})"
            ) from None
        if response.status_code != 404:
            check(response, "removing superseded feedback")
