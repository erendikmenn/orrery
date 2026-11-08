"""How a framework app's result is judged, offline. Its real run is `just reality frameworks`."""

from pathlib import Path
from typing import Any

import pytest

from orrery_reality import frameworks
from orrery_reality.budget import HAIKU
from orrery_reality.process import ENV_FORBIDDEN

ANSWERED = {"status": 200, "usage": {"prompt_tokens": 1, "completion_tokens": 1}}
TOOLS = {"status": 400, "code": "tool_calling_unsupported"}


def test_an_app_worked_only_with_answers_a_clean_exit_and_a_passing_audit() -> None:
    assert frameworks.classify(0, [ANSWERED], None).status == "worked"


@pytest.mark.parametrize("returncode", [0, 1, None])
def test_a_tool_refusal_means_not_run_however_the_app_ended(returncode: int | None) -> None:
    outcome = frameworks.classify(returncode, [ANSWERED, TOOLS], None)
    assert outcome.status == "not_run"
    assert "native tool calling" in outcome.reason


def test_an_api_the_bridge_does_not_serve_means_not_run() -> None:
    outcome = frameworks.classify(1, [{"status": 404, "code": "unsupported_route"}], None)
    assert outcome.status == "not_run"
    assert "Responses" in outcome.reason


@pytest.mark.parametrize(
    ("returncode", "rows", "audit", "reason"),
    [
        (1, [ANSWERED], None, "exit 1"),
        (None, [ANSWERED], None, "exit None"),
        (0, [], None, "without a model call"),
        (0, [ANSWERED, {"status": 502, "code": "cli_error"}], None, "cli_error"),
        (0, [ANSWERED], "(10, 2) != (11, 2)", "stored tokens differ"),
    ],
)
def test_anything_else_is_a_failure_with_its_reason(
    returncode: int | None, rows: list[dict[str, Any]], audit: str | None, reason: str
) -> None:
    outcome = frameworks.classify(returncode, rows, audit)
    assert outcome.status == "failed"
    assert reason in outcome.reason


def test_an_app_gets_the_bridge_and_no_provider_key(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    for name in ENV_FORBIDDEN:
        monkeypatch.setenv(name, "value")
    env = frameworks.environment(
        "http://127.0.0.1:25600/v1", HAIKU, 4, tmp_path / "r.json", tmp_path
    )
    assert env["ORRERY_LAB_GATEWAY"] == "http://127.0.0.1:25600/v1"
    assert env["ORRERY_LAB_MODEL"] == HAIKU
    assert env["ORRERY_LAB_CASE"] == "1"
    assert not set(ENV_FORBIDDEN) & set(env)


def test_each_app_runs_in_its_own_locked_project() -> None:
    assert frameworks.command("vercel") == ["node", "js/lab/app.mjs"]
    assert "python/lab" in frameworks.command("langgraph")
    assert "python/lab/envs/crewai" in frameworks.command("crewai")
    assert frameworks.command("crewai")[-2:] == ["orrery_lab.run_app", "crewai"]
