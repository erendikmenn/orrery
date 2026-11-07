"""The guards are enforced in code; these cases never start a process."""

import json
from pathlib import Path

import pytest

from orrery_reality import budget as budget_module
from orrery_reality.budget import (
    HAIKU,
    LUNA,
    RUN_CAPS,
    TERRA,
    Budget,
    BudgetStop,
    check_codex_auth,
    read_codex_limits,
)
from orrery_reality.fixtures import opened_budget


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
    budget = opened_budget(tmp_path / "state", sessions)
    for index in range(RUN_CAPS[HAIKU]):
        budget.reserve(HAIKU, str(index))
    with pytest.raises(BudgetStop, match="used its 300 runs"):
        budget.reserve(HAIKU, "over")
    assert budget.used(HAIKU) == 300


def test_failed_runs_still_count_and_are_never_refunded(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.finish(budget.reserve(HAIKU, "one"), "rc=1")
    assert budget.used(HAIKU) == 1


def test_codex_models_have_no_run_cap(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    for index in range(400):
        budget.reserve(LUNA, f"l{index}")
    assert budget.reserve(TERRA, "t").ordinal == 1
    assert budget.used(LUNA) == 400


def test_codex_used_percent_is_recorded_and_stops_nothing(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "a", "50", used=99.5)
    budget = opened_budget(tmp_path / "state", sessions)
    budget.finish(budget.reserve(LUNA, "one"), "rc=0")
    reserve = next(row for row in budget.rows() if row["event"] == "reserve")
    assert reserve["codex_used_percent"] == 99.5
    assert budget.summary()["stops"] == []
    assert budget.summary()["codex_used_percent_last"] == 99.5


def test_credit_drop_stops_codex_permanently(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    rollout(sessions, "a", "100.4999")
    budget.finish(reservation, "rc=0")
    assert budget.stopped("codex") is not None
    rollout(sessions, "a", "500")
    with pytest.raises(BudgetStop, match="stopped"):
        budget.reserve(TERRA, "after")


def test_a_credit_drop_seen_at_reservation_refuses_that_run(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    rollout(sessions, "a", "1")
    with pytest.raises(BudgetStop, match="fell below"):
        budget.reserve(LUNA, "second")
    assert budget.used(LUNA) == 1


def test_a_vanished_balance_fails_closed(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    rollout(sessions, "a", None)
    with pytest.raises(BudgetStop, match="fell below"):
        budget.reserve(LUNA, "second")


def test_no_rate_limit_event_refuses_codex_without_counting(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    sessions.mkdir()
    budget = opened_budget(tmp_path / "state", sessions)
    with pytest.raises(BudgetStop, match="rate_limits"):
        budget.reserve(LUNA, "first")
    assert budget.used(LUNA) == 0


def test_only_the_three_named_models_are_permitted(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    for model in ("gpt-5.6-terra", "claude-haiku-4-5", "haiku"):
        with pytest.raises(BudgetStop, match="not a permitted"):
            budget.reserve(model, "x")


def test_a_claude_stop_does_not_touch_codex(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.stop("claude", "rate limited")
    with pytest.raises(BudgetStop, match="rate limited"):
        budget.reserve(HAIKU, "x")
    assert budget.reserve(LUNA, "y").ordinal == 1


def test_a_rollout_with_nothing_to_say_yet_does_not_hide_a_reading(tmp_path: Path) -> None:
    """Runs go in parallel, and a rollout that is starting has written no event."""
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "7")
    (sessions / "rollout-new.jsonl").write_text('{"type":"session_meta","payload":{}}\n')
    assert str(read_codex_limits(sessions).balance) == "7"


def torn(sessions: Path, name: str) -> None:
    (sessions / f"rollout-{name}.jsonl").write_text('{"payload":{"rate_limits":{"credits":{"ba')


def test_a_torn_reading_refuses_the_run_and_is_not_passed_over(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    torn(sessions, "new")
    with pytest.raises(BudgetStop, match="torn"):
        budget.reserve(LUNA, "second")
    assert budget.used(LUNA) == 1


def test_a_run_is_held_to_its_own_rollout_not_to_an_older_one(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    rollout(sessions, "t1", "99")
    rollout(sessions, "z-newer", "100")
    budget.finish(reservation, "rc=0", thread="t1")
    assert budget.stopped("codex") is not None
    finish = next(row for row in budget.rows() if row["event"] == "finish")
    assert finish["codex_source"] == "rollout-t1.jsonl"


def test_a_finished_run_with_no_reading_of_its_own_stops_codex(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    (sessions / "rollout-t1.jsonl").write_text('{"type":"session_meta","payload":{}}\n')
    budget.finish(reservation, "rc=0", thread="t1")
    assert "no rate_limits" in str(budget.stopped("codex"))


def test_a_finished_run_with_a_torn_reading_stops_codex(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    torn(sessions, "t1")
    budget.finish(reservation, "rc=0", thread="t1")
    assert "torn" in str(budget.stopped("codex"))


def test_a_run_that_reached_no_model_may_leave_no_reading(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    (sessions / "rollout-t1.jsonl").write_text('{"type":"session_meta","payload":{}}\n')
    budget.finish(reservation, "rc=1", thread="t1", excused=True)
    assert budget.stopped("codex") is None


def test_a_killed_run_tears_a_reading_and_the_next_run_still_starts(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "old", "100")
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")
    torn(sessions, "t1")
    budget.finish(reservation, "rc=-9", thread="t1", excused=True)
    assert budget.stopped("codex") is None
    assert budget.reserve(LUNA, "second").ordinal == 2


def test_an_unreadable_rollout_is_recorded_and_the_run_keeps_its_result(
    tmp_path: Path, sessions: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    reservation = budget.reserve(LUNA, "first")

    def denied(_: Path) -> None:
        raise PermissionError("denied")

    monkeypatch.setattr(budget_module, "rate_limits_in", denied)
    budget.finish(reservation, "rc=0", thread="a")
    finish = next(row for row in budget.rows() if row["event"] == "finish")
    assert finish["codex_reading_error"] == "denied"
    assert budget.stopped("codex") == "denied"


def test_no_balance_on_the_first_reading_refuses_the_run(tmp_path: Path) -> None:
    sessions = tmp_path / "sessions"
    rollout(sessions, "a", None)
    budget = opened_budget(tmp_path / "state", sessions)
    with pytest.raises(BudgetStop, match=r"no credits\.balance"):
        budget.reserve(LUNA, "first")
    assert budget.used(LUNA) == 0


def test_any_fall_from_the_highest_balance_is_a_spend(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    rollout(sessions, "a", "500")
    budget.reserve(LUNA, "topped up")
    rollout(sessions, "a", "150")
    with pytest.raises(BudgetStop, match="fell below"):
        budget.reserve(LUNA, "after the fall")


@pytest.mark.parametrize("text", ["", "   \n"])
def test_a_ledger_that_is_gone_refuses_every_run(tmp_path: Path, sessions: Path, text: str) -> None:
    budget = Budget(tmp_path / "state", sessions)
    with pytest.raises(BudgetStop, match="budget-open"):
        budget.reserve(HAIKU, "x")
    (tmp_path / "state").mkdir(exist_ok=True)
    budget.ledger.write_text(text)
    with pytest.raises(BudgetStop, match="budget-open"):
        budget.reserve(LUNA, "y")


def test_a_removed_ledger_does_not_give_the_runs_back(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.stop("claude", "limited")
    budget.ledger.unlink()
    with pytest.raises(BudgetStop, match="missing or empty"):
        budget.reserve(HAIKU, "x")


def test_an_opened_ledger_carries_what_was_spent(tmp_path: Path, sessions: Path) -> None:
    budget = Budget(tmp_path / "state", sessions)
    budget.open_ledger(RUN_CAPS[HAIKU] - 1, "100.5")
    assert budget.summary()["models"][HAIKU]["used"] == RUN_CAPS[HAIKU] - 1
    assert budget.reserve(HAIKU, "last").ordinal == RUN_CAPS[HAIKU]
    with pytest.raises(BudgetStop, match="used its 300 runs"):
        budget.reserve(HAIKU, "over")
    assert budget.summary()["credit_baseline"] == "100.5"


def test_a_ledger_is_never_opened_twice(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    with pytest.raises(BudgetStop, match="never opened twice"):
        budget.open_ledger(0)


@pytest.mark.parametrize(
    ("text", "why"),
    [
        ('{"auth_mode": "apikey"}', "not signed in through ChatGPT"),
        ('{"auth_mode": "chatgpt", "OPENAI_API_KEY": "sk-not-real"}', "holds an API key"),
        ("not json", "cannot be read"),
        ("[]", "not signed in through ChatGPT"),
    ],
)
def test_codex_off_chatgpt_sign_in_is_refused(tmp_path: Path, text: str, why: str) -> None:
    path = tmp_path / "auth.json"
    path.write_text(text)
    with pytest.raises(BudgetStop, match=why) as caught:
        check_codex_auth(path)
    assert "sk-not-real" not in str(caught.value)


def test_a_missing_sign_in_refuses_codex_and_leaves_claude_alone(
    tmp_path: Path, sessions: Path
) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.auth.unlink()
    with pytest.raises(BudgetStop, match="sign-in cannot be read"):
        budget.reserve(LUNA, "x")
    assert budget.used(LUNA) == 0
    assert budget.reserve(HAIKU, "y").ordinal == 1


def test_a_reservation_names_the_rollout_it_read(tmp_path: Path, sessions: Path) -> None:
    budget = opened_budget(tmp_path / "state", sessions)
    budget.reserve(LUNA, "first")
    reserve = next(row for row in budget.rows() if row["event"] == "reserve")
    assert reserve["codex_source"] == "rollout-a.jsonl"
