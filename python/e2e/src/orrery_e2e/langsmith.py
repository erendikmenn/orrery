"""Helpers for driving the langsmith SDK against orrery.

The suite talks to the orrery under test only: LangSmith settings of the
shell (API keys, endpoints, projects, workspaces) are removed from the
test process and from the processes it starts, so a developer's own
LangSmith key is never sent anywhere.
"""

from __future__ import annotations

import datetime
import json
import os
import urllib.error
import urllib.request
import uuid
from typing import Any

import langsmith

_SETTING_PREFIXES = ("LANGSMITH_", "LANGCHAIN_")


def clean_environment() -> None:
    """Removes every ``LANGSMITH_*`` and ``LANGCHAIN_*`` variable from this process."""
    for name in list(os.environ):
        if name.startswith(_SETTING_PREFIXES):
            del os.environ[name]


def langsmith_url(endpoint: str) -> str:
    """The ``LANGSMITH_ENDPOINT`` of the orrery at ``endpoint``."""
    return f"{endpoint}/langsmith"


def client(endpoint: str, **kwargs: Any) -> langsmith.Client:
    """A client of the orrery at ``endpoint`` (local mode: no API key)."""
    return langsmith.Client(api_url=langsmith_url(endpoint), api_key=None, **kwargs)


def subprocess_env(endpoint: str, project: str) -> dict[str, str]:
    """The environment of a process that traces into ``project`` of orrery."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(_SETTING_PREFIXES)}
    env["LANGSMITH_ENDPOINT"] = langsmith_url(endpoint)
    env["LANGSMITH_TRACING"] = "true"
    env["LANGSMITH_PROJECT"] = project
    return env


def unique_project(prefix: str) -> str:
    """A project name no other test uses."""
    return f"e2e-{prefix}-{uuid.uuid4().hex[:10]}"


def dotted_order_segment(start_time: datetime.datetime, run_id: uuid.UUID) -> str:
    """One ``dotted_order`` segment, formatted as the SDKs do."""
    utc = start_time.astimezone(datetime.UTC)
    return utc.strftime("%Y%m%dT%H%M%S%fZ") + str(run_id)


def post_json(url: str, body: object) -> tuple[int, Any]:
    """POSTs ``body`` as JSON; returns the status and the decoded answer."""
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return int(response.status), json.load(response)
    except urllib.error.HTTPError as error:
        return int(error.code), json.load(error)
