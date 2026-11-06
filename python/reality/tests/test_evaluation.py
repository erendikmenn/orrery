"""What the evaluator path decides by itself, offline. Its real run is `just reality evaluate`."""

import json
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import bridge, evaluation
from orrery_reality.budget import HAIKU, LUNA
from orrery_reality.scenario import CANNOT_FIX, FIX_CALC, SCENARIOS

MESSAGES = [{"role": "user", "content": "Is 2 + 2 equal to 5?"}]


def row(
    model: str = HAIKU, answer: str = "no", status: int = 200, prompt: int = 10, run: str = "a"
) -> dict[str, Any]:
    return {
        "model": model,
        "status": status,
        "messages_sha256": bridge.digest(MESSAGES),
        "answer_sha256": evaluation.truth.sha256(answer),
        "run": f"{run}-{answer}",
        "usage": {"prompt_tokens": prompt, "completion_tokens": 1},
    }


@pytest.mark.parametrize(
    "states",
    [
        [],
        ["queued", "leased", "succeeded"],
        ["leased", "succeeded"],
        ["succeeded"],
        ["queued", "succeeded"],
        ["queued", "leased", "queued", "leased", "failed"],
    ],
)
def test_a_lifecycle_may_miss_states_between_polls(states: list[str]) -> None:
    assert evaluation.legal_lifecycle(states)


@pytest.mark.parametrize(
    "states",
    [
        ["succeeded", "leased"],
        ["failed", "queued"],
        ["succeeded", "failed"],
        ["queued", "queued2"],
    ],
)
def test_nothing_leaves_a_terminal_state(states: list[str]) -> None:
    assert not evaluation.legal_lifecycle(states)


def test_a_stored_call_matches_only_its_model_messages_and_answer() -> None:
    calls = evaluation.bridge_calls([row(answer="yes"), row(answer="no")])

    def match(model: str, messages: Any, answer: str) -> dict[str, Any] | None:
        return evaluation.matched_call(calls, model, messages, answer, (10, 1), set())

    assert match(HAIKU, MESSAGES, "no") == row(answer="no")
    assert match(HAIKU, MESSAGES, "maybe") is None
    assert match(LUNA, MESSAGES, "no") is None
    assert match(HAIKU, [*MESSAGES, *MESSAGES], "no") is None


def test_a_refused_call_cannot_be_the_match_of_a_stored_one() -> None:
    calls = evaluation.bridge_calls([row(status=403)])
    assert evaluation.matched_call(calls, HAIKU, MESSAGES, "no", (10, 1), set()) is None


def test_two_equal_calls_each_claim_the_record_with_their_own_tokens() -> None:
    calls = evaluation.bridge_calls([row(prompt=12, run="a"), row(prompt=10, run="b")])
    claimed: set[str] = set()
    first = evaluation.matched_call(calls, HAIKU, MESSAGES, "no", (10, 1), claimed)
    second = evaluation.matched_call(calls, HAIKU, MESSAGES, "no", (12, 1), claimed)
    assert first == row(prompt=10, run="b")
    assert second == row(prompt=12, run="a")


def test_one_record_cannot_back_two_stored_calls() -> None:
    calls = evaluation.bridge_calls([row()])
    claimed: set[str] = set()
    assert evaluation.matched_call(calls, HAIKU, MESSAGES, "no", (10, 1), claimed) is not None
    assert evaluation.matched_call(calls, HAIKU, MESSAGES, "no", (10, 1), claimed) is None


def test_the_expected_queue_holds_runs_a_judge_marked_false() -> None:
    entries = [
        {"run_id": "a", "key": "agent_finished", "score": False},
        {"run_id": "b", "key": "agent_finished", "score": True},
        {"run_id": "c", "key": "matches_reference", "score": 0},
        {"run_id": "d", "key": "nonempty", "score": False},
        {"run_id": "e", "key": "agent_finished", "score": None, "is_error": True},
        {"run_id": "f", "key": "agent_finished", "score": False, "is_error": True},
    ]
    keys = {"agent_finished", "matches_reference"}
    assert evaluation.feedback_expected_in_queue(entries, keys) == {"a", "c"}


def test_agreement_counts_verdicts_against_ground_truth_per_judge() -> None:
    rows = [
        {"judge": HAIKU, "expected": True, "verdict": True},
        {"judge": HAIKU, "expected": False, "verdict": True},
        {"judge": LUNA, "expected": False, "verdict": False},
    ]
    assert evaluation.agreement(rows) == {
        HAIKU: {"agree": 1, "disagree": 1},
        LUNA: {"agree": 1},
    }


def test_checks_keep_failures_as_evidence_and_go_on() -> None:
    checks = evaluation.Checks()
    assert checks.check("good", True)
    assert not checks.check("bad", False, {"stored": 1})
    summary = checks.summary()
    assert (summary["checks"], summary["failed"]) == (2, 1)
    assert summary["failures"][0]["detail"] == {"stored": 1}


def test_the_control_example_is_the_only_one_with_a_wrong_reference() -> None:
    assert [right for _, _, right in evaluation.EXAMPLES] == [True, True, False]


def test_every_target_is_judged_by_another_model() -> None:
    assert all(target != judge for target, judge in evaluation.PAIRS)
    assert {target for target, _ in evaluation.PAIRS} == set(evaluation.MODELS)


def test_the_judge_schemas_name_their_feedback_keys() -> None:
    assert set(evaluation.TASK_SCHEMA["properties"]) == {"reasoning", "agent_finished"}  # type: ignore[call-overload]
    assert set(evaluation.MATCH_SCHEMA["properties"]) == {"reasoning", "matches_reference"}  # type: ignore[call-overload]
    assert "{{outputs.final_text}}" in json.dumps(evaluation.TASK_MESSAGES)


def test_ground_truth_of_the_task_comes_from_the_sandbox_alone(tmp_path: Path) -> None:
    (tmp_path / "calc.py").write_text("def add(a, b):\n    return a - b\n")
    assert not evaluation.task_finished(tmp_path)
    (tmp_path / "calc.py").write_text("def add(a, b):\n    return a + b\n")
    assert not evaluation.task_finished(tmp_path)
    (tmp_path / "NOTES.txt").write_text("fixed\n")
    (tmp_path / "__pycache__").mkdir()
    assert evaluation.task_finished(tmp_path)


def test_the_task_a_run_cannot_do_is_the_same_task_without_writes() -> None:
    assert CANNOT_FIX.prompt == FIX_CALC.prompt
    assert CANNOT_FIX.files == FIX_CALC.files
    assert CANNOT_FIX.writes is False
    assert "Edit" not in CANNOT_FIX.tools
    assert SCENARIOS["cannot-fix"] is CANNOT_FIX
