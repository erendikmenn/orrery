"""The guards are enforced in code; these cases never start a process."""

import json
from pathlib import Path

import pytest

from orrery_reality.budget import (
    HAIKU,
    LUNA,
    RUN_CAPS,
    TERRA,
    Budget,
    BudgetStop,
    read_codex_limits,
)


def rollout(sessions: Path, name: str, balance: str | None, used: float = 1.0) -> None:
    sessions.mkdir(parents=True, exist_ok=True)
    limits = {
        "primary": {"used_percent": used},
        "credits": {"balance": balance},
        "rate_limit_reached_type": None,
    }
    line = {"type": "event_msg", "payload": {"type": "token_count", "rate_limits": limits}}
    (sessions / f"rollout-{name}.jsonl").write_text(json.dumps(line) + "\n")


@pytest.fixture
def sessions(tmp_path: Path) -> Path:
    path = tmp_path / "sessions"
    rollout(path, "a", "100.5")
    return path


def test_haiku_cap_counts_every_reservation_and_refuses_the_next(
    tmp_path: Path, sessions: Path
) -> None:
    budget = Budget(tmp_path / "state", sessions)
    for index in range(RUN_CAPS[HAIKU]):
        budget.reserve(HAIKU, str(index))
    with pytest.raises(BudgetStop, match="used its 300 runs"):
        budget.reserve(HAIKU, "over")
    assert budget.used(HAIKU) == 300


def test_failed_runs_still_count_and_are_never_refunded(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    budget.finish(budget.reserve(HAIKU, "one"), "rc=1")
    assert budget.used(HAIKU) == 1


def test_codex_models_have_no_run_cap(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    for index in range(400):
        budget.reserve(LUNA, f"l{index}")
    assert budget.reserve(TERRA, "t").ordinal == 1
    assert budget.used(LUNA) == 400


def test_codex_used_percent_is_recorded_and_stops_nothing(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "a", "50", used=99.5)
    budget = Budget(tmp_path / "state", sessions)
    budget.finish(budget.reserve(LUNA, "one"), "rc=0")
    reserve = next(row for row in budget.rows() if row["event"] == "reserve")
    assert reserve["codex_used_percent"] == 99.5
    assert budget.summary()["stops"] == []
    assert budget.summary()["codex_used_percent_last"] == 99.5


def test_credit_drop_stops_codex_permanently(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    rollout(sessions, "a", "100.4999")
    budget.finish(reservation, "rc=0")
    assert budget.stopped("codex") is not None
    rollout(sessions, "a", "500")
    with pytest.raises(BudgetStop, match="stopped"):
        budget.reserve(TERRA, "after")


def test_a_credit_drop_seen_at_reservation_refuses_that_run(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    rollout(sessions, "a", "1")
    with pytest.raises(BudgetStop, match="fell below"):
        budget.reserve(LUNA, "second")
    assert budget.used(LUNA) == 1


def test_a_vanished_balance_fails_closed(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    rollout(sessions, "a", None)
    with pytest.raises(BudgetStop, match="fell below"):
        budget.reserve(LUNA, "second")


def test_no_rate_limit_event_refuses_codex_without_counting(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    sessions.mkdir()
    budget = Budget(tmp_path / "state", sessions)
    with pytest.raises(BudgetStop, match="rate_limits"):
        budget.reserve(LUNA, "first")
    assert budget.used(LUNA) == 0


def test_only_the_three_named_models_are_permitted(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    for model in ("gpt-5.6-terra", "claude-haiku-4-5", "haiku"):
        with pytest.raises(BudgetStop, match="not a permitted"):
            budget.reserve(model, "x")


def test_a_claude_stop_does_not_touch_codex(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    budget.stop("claude", "rate limited")
    with pytest.raises(BudgetStop, match="rate limited"):
        budget.reserve(HAIKU, "x")
    assert budget.reserve(LUNA, "y").ordinal == 1


def test_newest_rollout_with_an_event_wins(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "7")
    (sessions / "rollout-new.jsonl").write_text('{"type":"session_meta","payload":{}}\n')
    assert str(read_codex_limits(sessions).balance) == "7"
