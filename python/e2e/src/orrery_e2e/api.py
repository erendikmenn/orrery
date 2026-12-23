"""Reading runs back through orrery's own API (``/api/v1``,
``api/openapi.yaml``), in local mode (no API key) unless a call is given
one.

The end-to-end tests read what the SDKs sent both through the
LangSmith-compatible API (the SDKs' own ``read_run`` / ``list_runs``) and
through this API, which the UI uses.
"""

from __future__ import annotations

import datetime
import json
import urllib.error
import urllib.parse
import urllib.request
import uuid
from typing import Any

#: How far back run queries look; the tests trace just before reading.
QUERY_WINDOW = datetime.timedelta(days=2)


class ApiError(Exception):
    """A non-2xx answer of the orrery API."""

    def __init__(self, status: int, body: Any) -> None:
        super().__init__(f"{status}: {body}")
        self.status = status
        self.body = body


def _request(
    endpoint: str, method: str, path: str, body: object | None = None, key: str | None = None
) -> Any:
    # Credential request bodies and authentication headers contain secrets.
    # pytest must not render this transport frame or its arguments.
    __tracebackhide__ = True
    data = None if body is None else json.dumps(body).encode()
    headers = {"Accept": "application/json"}
    if key is not None:
        headers["x-api-key"] = key
    if data is not None:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        f"{endpoint}/api/v1{path}", data=data, headers=headers, method=method
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            raw = response.read()
    except urllib.error.HTTPError as error:
        raise ApiError(int(error.code), json.load(error)) from None
    return json.loads(raw) if raw else None


def get(endpoint: str, path: str, *, key: str | None = None, **params: str) -> Any:
    """``GET /api/v1{path}?{params}`` (with the API key ``key``, if given)."""
    query = f"?{urllib.parse.urlencode(params)}" if params else ""
    return _request(endpoint, "GET", f"{path}{query}", key=key)


def post(endpoint: str, path: str, body: object, *, key: str | None = None) -> Any:
    """``POST /api/v1{path}`` with a JSON body (and the API key ``key``,
    if given)."""
    __tracebackhide__ = True
    return _request(endpoint, "POST", path, body, key=key)


def put(endpoint: str, path: str, body: object, *, key: str | None = None) -> Any:
    """``PUT /api/v1{path}`` with a JSON body."""
    __tracebackhide__ = True
    return _request(endpoint, "PUT", path, body, key=key)


def delete(endpoint: str, path: str, *, key: str | None = None) -> Any:
    """``DELETE /api/v1{path}`` (with the API key ``key``, if given)."""
    return _request(endpoint, "DELETE", path, key=key)


def run(endpoint: str, run_id: uuid.UUID | str, trace_id: uuid.UUID | None = None) -> Any:
    """The run detail (``GET /runs/{run_id}``)."""
    params = {"trace_id": str(trace_id)} if trace_id else {}
    return get(endpoint, f"/runs/{run_id}", **params)


def payload(endpoint: str, run_id: uuid.UUID | str, field: str) -> Any:
    """A full payload value (``GET /runs/{run_id}/payloads/{field}``)."""
    return get(endpoint, f"/runs/{run_id}/payloads/{field}")


def trace(endpoint: str, trace_id: uuid.UUID | str) -> Any:
    """The trace tree (``GET /traces/{trace_id}``)."""
    return get(endpoint, f"/traces/{trace_id}")


def project(endpoint: str, project_id: uuid.UUID | str) -> Any:
    """A project (``GET /projects/{project_id}``)."""
    return get(endpoint, f"/projects/{project_id}")


def query_runs(
    endpoint: str, project_id: uuid.UUID | str, *, key: str | None = None, **extra: Any
) -> list[Any]:
    """Every run of a project started in the last two days, newest first
    (``POST /runs/query``, every page)."""
    now = datetime.datetime.now(datetime.UTC)
    body: dict[str, Any] = {
        "project_ids": [str(project_id)],
        "time_range": {
            "from": (now - QUERY_WINDOW).isoformat(),
            "to": (now + datetime.timedelta(minutes=10)).isoformat(),
        },
        "limit": 200,
        **extra,
    }
    runs: list[Any] = []
    while True:
        page = post(endpoint, "/runs/query", body, key=key)
        runs.extend(page["items"])
        if page["next_cursor"] is None:
            return runs
        body["cursor"] = page["next_cursor"]


def value(detail: Any, field: str) -> Any:
    """The inline value of a payload field of a run detail."""
    payload_value = detail[field]
    assert payload_value["offloaded"] is False, f"{field} was offloaded"
    return payload_value["value"]
