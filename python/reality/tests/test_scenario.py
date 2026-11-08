"""The campaign's catalog says what it covers, and a scenario cannot lie about its own work."""

from orrery_reality import sandbox, truth
from orrery_reality.scenario import CATALOG, SCENARIOS, Scenario
from orrery_reality.transcript import RunRecord

COVERED = {
    "plain",
    "files",
    "shell",
    "failure",
    "killed",
    "refusal",
    "big",
    "text",
    "hostile",
    "session",
    "nested",
    "parallel",
}


def run_with(text: str) -> RunRecord:
    return RunRecord("claude", "m", "1", "s", "p", text, None, 1, 2, (), (), None)


def test_the_catalog_covers_every_kind_of_work_with_at_least_thirty_scenarios() -> None:
    assert len(SCENARIOS) >= 30
    assert {scenario.category for scenario in SCENARIOS.values()} == COVERED


def test_every_scenario_can_be_found_by_a_word_of_its_own_prompt() -> None:
    for scenario in SCENARIOS.values():
        assert scenario.search_term
        assert scenario.search_term in scenario.prompt


def test_a_scenario_that_cannot_write_expects_no_change() -> None:
    for scenario in CATALOG:
        if not scenario.writes:
            assert scenario.expected_changes == {"added": [], "modified": [], "removed": []}


def test_every_step_uses_a_tool_the_scenario_gives() -> None:
    for scenario in SCENARIOS.values():
        assert {step.tool for step in scenario.steps} <= set(scenario.tools)


def test_the_shell_allowlist_has_no_way_around_the_sandbox() -> None:
    for scenario in SCENARIOS.values():
        assert not [rule for rule in scenario.allow if "rm" in rule or "curl" in rule]
        assert "Bash(*)" not in scenario.allow


def test_outcome_reads_the_answer_and_the_sandbox(tmp_path) -> None:  # type: ignore[no-untyped-def]
    scenario = Scenario(
        "s",
        "p",
        {},
        answer_has=("ankara",),
        answer_lacks=("istanbul",),
        file_has={"a.txt": "yes"},
        file_lacks={"a.txt": "no"},
    )
    box = sandbox.create({"a.txt": "yes\n"}, tmp_path)
    assert truth.outcome(scenario, run_with("ANKARA"), box) == {"as_expected": True, "misses": []}
    (box / "a.txt").write_text("no\n")
    missed = truth.outcome(scenario, run_with("Istanbul"), box)
    assert not missed["as_expected"]
    assert len(missed["misses"]) == 4


def test_a_scenario_with_nothing_to_look_for_asserts_nothing(tmp_path) -> None:  # type: ignore[no-untyped-def]
    run = run_with("anything at all")
    assert SCENARIOS["burst"].asserts is False
    assert truth.outcome(SCENARIOS["burst"], run, tmp_path) == {
        "as_expected": None,
        "misses": [],
        "not_asserted": True,
    }
    assert SCENARIOS["fix-calc"].asserts is True
