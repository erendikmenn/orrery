"""The Pydantic AI lab app on a running orrery: a stub provider, and no key anywhere.

The child is the unmodified `run_app.py`, started as the lab starts it. It
reconciles every span against the public API itself, attribute by attribute, so
its exit status already says that what the framework exports fits orrery.

This is trace evidence only. A stub says nothing about a real provider, so it
does not re-admit a framework (docs/testing/lab-admission.md).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from orrery_e2e import api

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab"))
from orrery_lab import runner
from orrery_lab.audit_usage import audit
from orrery_lab.stub_provider import StubProvider, usage

ROOT = Path(__file__).resolve().parents[3]
ORDER_ID, STATUS = 42, "shipped"
REFUSAL = "Input should be a valid string"
# A first run on a fresh machine also installs the locked environment.
CHILD_TIMEOUT_S = 300

pytestmark = pytest.mark.e2e


def part(run: dict[str, Any], field: str, message: int) -> dict[str, Any]:
    """The first part of a stored message; each message here has only one."""
    parts = api.value(run, field)["messages"][message]["parts"]
    assert len(parts) == 1, parts
    first: dict[str, Any] = parts[0]
    return first


def test_the_app_reconciles_and_its_retry_is_visible(orrery_endpoint: str, tmp_path: Path) -> None:
    result_path = tmp_path / "result.json"
    with StubProvider(ORDER_ID, STATUS) as stub:
        environment = runner.app_environment(
            {**os.environ, "ORRERY_E2E_ENDPOINT": orrery_endpoint},
            gateway=stub.url,
            model="gpt-4o-mini",
            case=0,
            result=result_path,
            crewai_storage=tmp_path / "crewai-storage",
        )
        process = subprocess.run(
            runner.app_command("pydantic-ai"),
            env=environment,
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=CHILD_TIMEOUT_S,
            check=False,
        )
    assert process.returncode == 0, process.stderr[-2000:]
    result = json.loads(result_path.read_text())
    assert json.loads(result["answer"]) == {"status": STATUS}
    assert result["egress_attempts"] == []

    # The provider saw the refusal go back, and answered it.
    assert len(stub.requests) == 3
    assert REFUSAL in json.dumps(stub.requests[2]["messages"][-1])

    # The stored trace shows the same retry.
    rows = [api.run(orrery_endpoint, row["id"]) for row in result["runs"]]
    chats = [row for row in rows if row["run_type"] == "llm"]
    assert len(chats) == 3
    assert [part(chat, "outputs", 0)["name"] for chat in chats] == [
        "lookup_order",
        "final_result",
        "final_result",
    ]
    refused, retried = part(chats[1], "outputs", 0), part(chats[2], "outputs", 0)
    answer = part(chats[2], "inputs", -1)
    assert answer["type"] == "tool_call_response"
    assert answer["id"] == refused["id"]
    assert answer["id"] != retried["id"]
    # 2.0.0 sends the refusal as text and later releases as a list of errors.
    assert REFUSAL in json.dumps(answer["result"])

    # Real-shaped usage: tokens match the provider's ledger, leaf by leaf, and the
    # details the normalizer reads arrive.
    totals = audit(
        orrery_endpoint, {"app": "pydantic-ai", "runs": result["runs"], "calls": stub.calls}
    )
    assert totals["prompt_tokens"] == sum(usage(step)["prompt_tokens"] for step in range(3))
    assert totals["completion_tokens"] == sum(usage(step)["completion_tokens"] for step in range(3))
    for step, chat in enumerate(chats):
        details = usage(step)["prompt_tokens_details"]
        assert (
            chat["usage_details"]["input_token_details"]["cache_read"] == details["cached_tokens"]
        )
