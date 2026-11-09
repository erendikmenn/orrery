"""A mutation score must be hard to overstate: scoring, groups, disk floor, memory limit."""

from __future__ import annotations

import json
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import mutants

CONFIG = """exclude_re = [
  # equivalent: the two branches return the same value
  "replace a with b",
]
"""


def group(**overrides: Any) -> mutants.Group:
    entry = {
        "id": "egress",
        "name": "Egress",
        "needs_stack": False,
        "mutation_score": 90.0,
        "files": ["crates/x/src/policy.rs", "crates/x/src/other.rs"],
        "scope": [{"files": ["crates/x/src/policy.rs"], "mutation_score": 100.0}],
    }
    return mutants.parse_group({**entry, **overrides})


def outcome(file: str, summary: str, name: str = "replace a with b") -> dict[str, Any]:
    return {"scenario": {"Mutant": {"file": file, "name": name}}, "summary": summary}


def outcomes(*mutant_outcomes: dict[str, Any]) -> dict[str, Any]:
    baseline = {"scenario": "Baseline", "summary": "Success"}
    return {"outcomes": [baseline, *mutant_outcomes], "total_mutants": len(mutant_outcomes)}


def repository(root: Path, groups: str, config: str = CONFIG) -> Path:
    (root / ".cargo").mkdir()
    (root / ".cargo/mutant-groups.toml").write_text(groups)
    (root / ".cargo/mutants.toml").write_text(config)
    (root / "crates/x/src").mkdir(parents=True)
    (root / "crates/x/tests").mkdir()
    (root / "crates/x/src/lib.rs").write_text("")
    return root


GROUP_TOML = """
[[group]]
id = "x"
name = "X"
needs_stack = false
mutation_score = 90.0
files = ["crates/x/src/lib.rs"]
"""


def test_committed_config_is_valid() -> None:
    assert mutants.validate() == []


def test_thresholds_are_those_of_the_plan() -> None:
    thresholds = {
        group.id: {scope.name: scope.threshold for scope in group.scopes}
        for group in mutants.load_groups().values()
    }
    assert thresholds == {
        "merge": {"all": 95.0},
        "time-ids": {"all": 90.0},
        "pricing": {"all": 90.0},
        "auth": {"all": 100.0},
        "crypto": {"all": 100.0},
        "egress": {"policy.rs": 100.0, "others": 90.0},
        "queue": {"all": 85.0},
        "decoders": {"budget.rs": 90.0, "others": 85.0},
        "filters": {"all": 85.0},
        "scheduler": {"all": 85.0},
        "python-worker": {"all": 80.0},
        "workspace": {"all": None},
    }


def test_a_renamed_file_cannot_shrink_a_group(tmp_path: Path) -> None:
    root = repository(tmp_path, GROUP_TOML.replace("lib.rs", "gone.rs"))
    assert mutants.validate(root) == ["x: crates/x/src/gone.rs matches no file"]


def test_a_group_with_container_tests_must_declare_its_stack(tmp_path: Path) -> None:
    root = repository(tmp_path, GROUP_TOML)
    assert mutants.validate(root) == []
    (root / "crates/x/tests/db.rs").write_text(
        '#[ignore = "needs containers: just test-integration"]\n'
    )
    assert mutants.validate(root) == ["x: needs_stack is false but ['x'] have container tests"]


def test_a_scope_file_must_belong_to_its_group(tmp_path: Path) -> None:
    scope = '\n[[group.scope]]\nfiles = ["crates/x/src/lost.rs"]\nmutation_score = 100.0\n'
    root = repository(tmp_path, GROUP_TOML + scope)
    assert mutants.validate(root) == ["x: scope file crates/x/src/lost.rs is not in the group"]


def test_an_accepted_survivor_needs_a_reason(tmp_path: Path) -> None:
    unreasoned = 'exclude_re = [\n  "replace a with b",\n]\n'
    root = repository(tmp_path, GROUP_TOML, unreasoned)
    assert len(mutants.validate(root)) == 1
    assert "no # equivalent: reason" in mutants.validate(root)[0]


def test_one_reason_covers_only_the_next_entry() -> None:
    config = CONFIG.replace('"replace a with b",\n', '"replace a with b",\n  "replace c with d",\n')
    problems = mutants.unjustified_exclusions(config)
    assert len(problems) == 1
    assert "replace c with d" in problems[0]
    assert mutants.unjustified_exclusions(CONFIG) == []


def test_outcomes_are_tallied_per_scope() -> None:
    tallies, not_killed = mutants.tally_cargo(
        group(),
        outcomes(
            outcome("crates/x/src/policy.rs", "CaughtMutant"),
            outcome("crates/x/src/other.rs", "CaughtMutant"),
            outcome("crates/x/src/other.rs", "MissedMutant", "replace other"),
            outcome("crates/x/src/other.rs", "Unviable"),
        ),
    )
    assert tallies["policy.rs"] == mutants.Tally(caught=1)
    assert tallies["others"] == mutants.Tally(caught=1, missed=1, unviable=1)
    assert not_killed == ["missed: replace other"]


def test_a_timeout_is_not_a_kill() -> None:
    tally = mutants.Tally(caught=9, timeout=1, unviable=5)
    assert tally.viable == 10
    assert tally.score == 90.0


def test_an_unviable_mutant_stays_out_of_the_score() -> None:
    assert mutants.Tally(caught=1, unviable=99).score == 100.0


def test_a_strict_file_cannot_be_averaged_away() -> None:
    tallies = {
        "policy.rs": mutants.Tally(caught=71, missed=1),
        "others": mutants.Tally(caught=1000),
    }
    results, passed = mutants.verdicts(group(), tallies)
    assert not passed
    assert [row["met"] for row in results] == [False, True]


def test_a_score_exactly_at_the_threshold_passes() -> None:
    tallies = {"policy.rs": mutants.Tally(caught=1), "others": mutants.Tally(caught=9, missed=1)}
    assert mutants.verdicts(group(), tallies)[1]


def test_a_scope_without_viable_mutants_fails() -> None:
    results, passed = mutants.verdicts(group(), {"others": mutants.Tally(caught=1)})
    assert not passed
    assert results[0]["score"] is None


def test_a_reported_group_has_no_gate() -> None:
    reported = group(mutation_score=None, scope=[])
    assert reported.threshold_label == "reported"
    assert mutants.verdicts(reported, {"all": mutants.Tally(missed=1)})[1]


def test_a_truncated_run_cannot_be_scored() -> None:
    truncated = outcomes(outcome("crates/x/src/policy.rs", "CaughtMutant"))
    truncated["total_mutants"] = 2
    with pytest.raises(mutants.RunError, match="1 outcomes of 2 mutants"):
        mutants.tally_cargo(group(), truncated)


def test_an_unknown_outcome_cannot_be_scored() -> None:
    with pytest.raises(mutants.RunError, match="unexpected outcome Failure"):
        mutants.tally_cargo(group(), outcomes(outcome("crates/x/src/policy.rs", "Failure")))


def mutmut_stats(**overrides: int) -> dict[str, int]:
    stats = {
        "killed": 8,
        "survived": 1,
        "no_tests": 1,
        "suspicious": 1,
        "timeout": 1,
        "segfault": 0,
        "skipped": 2,
        "check_was_interrupted_by_user": 0,
    }
    return {**stats, **overrides}


def test_a_mutant_no_test_reaches_counts_against_the_score() -> None:
    tally = mutants.tally_mutmut(mutmut_stats())
    assert tally == mutants.Tally(caught=8, missed=3, timeout=1, unviable=2)
    assert tally.viable == 12


def test_an_interrupted_mutmut_run_cannot_be_scored() -> None:
    with pytest.raises(mutants.RunError, match="interrupted"):
        mutants.tally_mutmut(mutmut_stats(check_was_interrupted_by_user=1))


def test_a_stack_group_runs_the_ignored_tests() -> None:
    stack = mutants.cargo_command(group(needs_stack=True), 3, Path("out"), [])
    plain = mutants.cargo_command(group(), 3, Path("out"), ["--shard", "1/4"])
    assert "--cargo-test-arg=--run-ignored=all" in stack
    assert "--cargo-test-arg=--run-ignored=all" not in plain
    assert plain[-2:] == ["--shard", "1/4"]
    assert plain.count("--file") == 2


def test_jobs_above_the_disk_budget_are_refused(capsys: pytest.CaptureFixture[str]) -> None:
    with pytest.raises(SystemExit):
        mutants.parse_arguments(["run", "merge", "--jobs", str(mutants.MAX_JOBS + 1)])
    assert "invalid choice" in capsys.readouterr().err


def test_eight_jobs_stay_within_the_32_cores() -> None:
    arguments, _ = mutants.parse_arguments(["run", "merge", "--jobs", "8"])
    assert arguments.jobs == mutants.MAX_JOBS == 8
    assert mutants.MAX_JOBS * int(mutants.BUILD_TASKS) <= 32
    assert mutants.MAX_JOBS * int(mutants.TEST_THREADS) <= 32
    command = mutants.cargo_command(group(), 8, Path("out"), [])
    assert command[command.index("--jobs") + 1] == "8"
    assert command[command.index("--jobserver-tasks") + 1] == "4"


def test_a_partial_run_keeps_the_full_result() -> None:
    full = mutants.output_directory(group(), [])
    assert full.name == "egress"
    assert mutants.output_directory(group(), ["--shard", "1/4"]) != full


def test_copies_build_apart_and_on_the_big_disk() -> None:
    env = mutants.mutant_environment({"CARGO_TARGET_DIR": "/shared"}, Path("/big/scratch"))
    assert "CARGO_TARGET_DIR" not in env
    assert env["TMPDIR"] == "/big/scratch"


def test_the_stage_keeps_paths_tests_find_by_depth(tmp_path: Path) -> None:
    work = mutants.stage_worker(tmp_path / "stage")
    copied = work / "mutants" / "tests" / "test_evaluators.py"
    assert (copied.parents[3] / "docs" / "contracts" / "evaluator-templates.json").is_file()
    assert (work / "src" / "orrery_worker" / "runtime.py").is_file()
    assert (work / "tests" / "test_evaluators.py").is_file()


def test_a_run_is_stopped_when_the_disk_fills(tmp_path: Path) -> None:
    pid_file = tmp_path / "child.pid"
    script = f"sleep 300 & echo $! > {pid_file}; wait"
    started = time.monotonic()
    code = mutants.supervise(
        ["bash", "-c", script],
        cwd=tmp_path,
        env={"PATH": "/usr/bin:/bin"},
        log=tmp_path / "run.log",
        floor_gib=60.0,
        free=lambda: 59.0,
        poll=0.2,
        grace=5.0,
    )
    assert code is None
    assert time.monotonic() - started < 30
    child = pid_file.read_text().strip()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if subprocess.run(["kill", "-0", child], capture_output=True, check=False).returncode:
            break
        time.sleep(0.05)
    else:
        pytest.fail("the job's child outlived the stop")


def test_a_finished_run_returns_its_exit_code(tmp_path: Path) -> None:
    code = mutants.supervise(
        ["bash", "-c", "echo hello; exit 2"],
        cwd=tmp_path,
        env={"PATH": "/usr/bin:/bin"},
        log=tmp_path / "run.log",
        floor_gib=60.0,
        free=lambda: 100.0,
    )
    assert code == 2
    assert (tmp_path / "run.log").read_text() == "hello\n"


def test_a_run_limits_every_process_before_either_runner_starts(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    applied: list[int] = []
    monkeypatch.setattr(mutants, "limit_memory", applied.append)
    monkeypatch.setattr(mutants, "OUTPUT_DIR", tmp_path)
    monkeypatch.setattr(mutants, "min_free_gib", lambda: 0.0)
    seen_by_runner: list[list[int]] = []

    def fake_runner(*_args: object) -> tuple[int, dict[str, mutants.Tally], list[str]]:
        seen_by_runner.append(list(applied))
        return 0, {"all": mutants.Tally(caught=1)}, []

    for tool, runner in (
        (mutants.CARGO_TOOL, "run_cargo_group"),
        (mutants.MUTMUT_TOOL, "run_mutmut_group"),
    ):
        monkeypatch.setattr(mutants, runner, fake_runner)
        monkeypatch.delenv(mutants.MEM_LIMIT_VARIABLE, raising=False)
        applied.clear()
        seen_by_runner.clear()
        code = mutants.run_group(group(tool=tool, scope=[]), 1, [])
        assert code == mutants.EXIT_PASSED
        assert seen_by_runner == [[8 * 1024**3]]
        monkeypatch.setenv(mutants.MEM_LIMIT_VARIABLE, "2.5")
        applied.clear()
        assert mutants.run_group(group(tool=tool, scope=[]), 1, []) == mutants.EXIT_PASSED
        assert seen_by_runner[-1] == [int(2.5 * 1024**3)]


@pytest.mark.parametrize("value", ["", "0", "-1", "nan", "inf", "eight"])
def test_a_limit_that_means_nothing_is_refused(value: str) -> None:
    with pytest.raises(mutants.ConfigError, match=mutants.MEM_LIMIT_VARIABLE):
        mutants.memory_limit_bytes({mutants.MEM_LIMIT_VARIABLE: value})


def test_a_refused_limit_starts_no_runner(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setenv(mutants.MEM_LIMIT_VARIABLE, "0")
    monkeypatch.setattr(mutants, "limit_memory", lambda _limit: pytest.fail("limited"))
    monkeypatch.setattr(mutants, "run_cargo_group", lambda *_args: pytest.fail("started"))
    assert mutants.run_group(group(), 1, []) == 2
    assert mutants.MEM_LIMIT_VARIABLE in capsys.readouterr().err


LIMIT_PROBE = """
import json, resource, subprocess, sys
sys.path.insert(0, sys.argv[1])
import mutants
mutants.limit_memory(mutants.memory_limit_bytes({mutants.MEM_LIMIT_VARIABLE: "0.5"}))
child = "import resource; print(resource.getrlimit(resource.RLIMIT_AS)[0]); bytearray(1 << 30)"
result = subprocess.run([sys.executable, "-c", child], capture_output=True, text=True)
print(json.dumps({"code": result.returncode, "out": result.stdout, "err": result.stderr}))
"""


def test_the_limit_is_inherited_and_stops_an_allocation_past_it(tmp_path: Path) -> None:
    tools = str(Path(__file__).resolve().parents[1])
    result = subprocess.run(
        [sys.executable, "-c", LIMIT_PROBE, tools],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=True,
    )
    child = json.loads(result.stdout)
    assert child["out"].strip() == str(1024**3 // 2)
    assert child["code"] != 0
    assert "MemoryError" in child["err"]


def test_a_stricter_limit_already_in_place_is_kept(tmp_path: Path) -> None:
    script = f"""
import resource, sys
sys.path.insert(0, {str(Path(__file__).resolve().parents[1])!r})
import mutants
resource.setrlimit(resource.RLIMIT_AS, (1 << 30, 1 << 30))
mutants.limit_memory(2 << 30)
print(resource.getrlimit(resource.RLIMIT_AS))
"""
    result = subprocess.run(
        [sys.executable, "-c", script], cwd=tmp_path, capture_output=True, text=True, check=True
    )
    assert result.stdout.strip() == str((1 << 30, 1 << 30))
