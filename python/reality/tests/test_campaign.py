"""What decides a campaign's order, its judges and its expected verdicts, without a stack."""

from orrery_reality import campaign
from orrery_reality.budget import HAIKU, LUNA, TERRA


def test_models_take_turns_within_a_repeat() -> None:
    jobs = campaign.jobs_of("t", ("a", "b"), (HAIKU, LUNA), 2)
    assert [(job.repeat, job.scenario, job.model) for job in jobs[:3]] == [
        (1, "a", HAIKU),
        (1, "a", LUNA),
        (1, "b", HAIKU),
    ]
    assert len({job.run_id for job in jobs}) == len(jobs)


def test_nobody_judges_its_own_work_and_haiku_runs_are_rationed() -> None:
    left = [1]
    assert campaign.judge_of({"model": HAIKU, "repeat": 1}, left, 1) == LUNA
    assert campaign.judge_of({"model": LUNA, "repeat": 1}, left, 1) == TERRA
    assert campaign.judge_of({"model": TERRA, "repeat": 2}, left, 1) == LUNA
    assert campaign.judge_of({"model": TERRA, "repeat": 1}, left, 1) == HAIKU
    assert left == [0]
    assert campaign.judge_of({"model": TERRA, "repeat": 1}, left, 1) == LUNA


def state(scenario: str, as_expected: bool | None) -> dict[str, object]:
    return {
        "job": {"scenario": scenario},
        "emitted": {"langsmith": [{"root_id": "root"}]},
        "family": {"langsmith": {"parent_run": "parent"}},
        "facts": [{"is_error": False, "outcome": {"as_expected": as_expected, "misses": []}}],
    }


def test_a_verdict_comes_from_the_scenario_and_the_sandbox() -> None:
    assert campaign.expected_verdicts(state("fix-calc", True))["root"]["expected"] is True
    assert campaign.expected_verdicts(state("fix-calc", False))["root"]["expected"] is False
    assert campaign.expected_verdicts(state("cannot-fix", True))["root"]["expected"] is False
    assert campaign.expected_verdicts(state("turns-edit", None))["root"]["expected"] is True


def test_the_parents_root_stands_for_a_family() -> None:
    assert set(campaign.expected_verdicts(state("parent-child", True))) == {"parent"}
