"""What decides a campaign's order, its judges and its expected verdicts, without a stack."""

import json
import pickle
from pathlib import Path
from typing import Any

import httpx
import pytest

from orrery_reality import campaign
from orrery_reality.budget import HAIKU, LUNA, TERRA, Budget
from orrery_reality.twin import IMPROVED_TWINS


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


def test_a_campaign_is_dated_by_the_commit_its_jobs_ran_at(tmp_path: Path) -> None:
    (tmp_path / "capture.json").write_text(json.dumps({"revision": "abc1234"}))
    mock: dict[str, Any] = {"case": {"kind": "mock", "directory": "/nowhere"}}
    real: dict[str, Any] = {"case": {"kind": "real", "directory": str(tmp_path)}}
    assert campaign.revision_of([mock, real]) == "abc1234"


def test_with_no_real_case_the_revision_is_the_checkouts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(campaign.pipeline, "revision", lambda: "head")
    assert campaign.revision_of([]) == "head"


def improved_campaign(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[str]:
    """A finished campaign of one scenario, whose stack calls only say that they happened."""
    home = tmp_path / "t"
    (home / "cases").mkdir(parents=True)
    (home / "states").mkdir()
    (home / "capture-index.json").write_text(json.dumps({"scenarios": ["fix-calc"]}))
    (home / "index.json").write_text(json.dumps({"cases": ["fix-calc--real"]}))
    monkeypatch.setattr(campaign, "COMPARE", tmp_path)
    monkeypatch.setattr(campaign.pipeline, "revision", lambda: "head")
    calls: list[str] = []

    def send(_: Any, scenario: Any, twin: Any, directory: Path, __: str) -> dict[str, Any]:
        home = directory / "twins" / f"{scenario.name}--{twin.name}"
        calls.append(f"ledgers {len(list(home.glob('*')))}" if home.exists() else "new")
        root = {"native": {"parent_run_id": None, "end_time": "t"}}
        label = f"{scenario.name}--{twin.name}"
        return {"case": {"label": label}, "state": {"runs": {"a": root}}}

    monkeypatch.setattr(campaign.matrix, "send_twin", send)
    monkeypatch.setattr(campaign.matrix, "settle", lambda *_: calls.append("settle"))
    monkeypatch.setattr(campaign.matrix, "replay_check", lambda *_: calls.append("replay"))
    monkeypatch.setattr(campaign.matrix, "log_check", lambda *_: calls.append("logs"))
    monkeypatch.setattr(campaign.matrix, "write_log_window", lambda *_: {})
    return calls


def test_improving_adds_the_twins_to_the_campaign_it_answers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = improved_campaign(tmp_path, monkeypatch)
    result = campaign.improve("t", None)  # type: ignore[arg-type]
    assert result == {"tag": "t", "improved_twins": len(IMPROVED_TWINS), "revision": "head"}
    assert calls[-3:] == ["settle", "replay", "logs"]
    index = json.loads((tmp_path / "t/index.json").read_text())
    assert index["improved_at"] == "head"
    assert sorted(index["cases"]) == sorted(
        ["fix-calc--real", *(f"fix-calc--{twin.name}" for twin in IMPROVED_TWINS)]
    )
    case = json.loads((tmp_path / f"t/cases/fix-calc--{IMPROVED_TWINS[0].name}.json").read_text())
    assert case["closed_roots"] == 1


def test_improving_again_forgets_what_the_emptied_stack_lost(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = improved_campaign(tmp_path, monkeypatch)
    for twin in IMPROVED_TWINS:
        stale = tmp_path / "t/twins" / f"fix-calc--{twin.name}"
        stale.mkdir(parents=True)
        (stale / f"ledger-{twin.channel}.jsonl").write_text("{}\n")
    campaign.improve("t", None)  # type: ignore[arg-type]
    assert calls[: len(IMPROVED_TWINS)] == ["new"] * len(IMPROVED_TWINS)


def finished_stages(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[str]:
    """A campaign whose stages are recorded, with stack calls that only say they happened."""
    home = tmp_path / "t"
    (home / "cases").mkdir(parents=True)
    (home / "states").mkdir()
    (home / "capture-index.json").write_text(json.dumps({"tag": "t"}))
    root = {"native": {"parent_run_id": None, "end_time": "t"}}
    (home / "states/a.json").write_text(json.dumps({"runs": {"a": root}}))
    item = {
        "case": {"label": "a", "kind": "mock"},
        "layers": {"L12": {"jobs": {}}, "L14": {"replay": {}}},
    }
    (home / "cases/a.json").write_text(json.dumps(item))
    monkeypatch.setattr(campaign, "COMPARE", tmp_path)
    monkeypatch.setattr(campaign.pipeline, "revision", lambda: "head")
    calls: list[str] = []
    monkeypatch.setattr(campaign.matrix, "settle", lambda *_: calls.append("settle"))
    monkeypatch.setattr(campaign.matrix, "replay_check", lambda *_: calls.append("replay"))
    monkeypatch.setattr(campaign.matrix, "log_check", lambda *_: calls.append("logs"))
    monkeypatch.setattr(campaign.matrix, "write_log_window", lambda *_: {})
    monkeypatch.setattr(campaign, "judge_stage", lambda *_: calls.append("judges"))
    return calls


def test_a_finish_goes_on_from_the_stage_it_stopped_at(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = finished_stages(tmp_path, monkeypatch)
    (tmp_path / "t/judge.json").write_text("[]")
    campaign.finish("t", None, Budget(tmp_path, tmp_path))  # type: ignore[arg-type]
    assert calls == ["logs"]


def test_a_stage_with_no_result_runs(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    calls = finished_stages(tmp_path, monkeypatch)
    item = json.loads((tmp_path / "t/cases/a.json").read_text())
    item["layers"] = {}
    (tmp_path / "t/cases/a.json").write_text(json.dumps(item))
    campaign.finish("t", None, Budget(tmp_path, tmp_path))  # type: ignore[arg-type]
    assert calls == ["settle", "judges", "replay", "logs"]


def test_every_model_needs_a_judge_and_none_judges_itself() -> None:
    chosen = [f"{HAIKU}={LUNA}", f"{LUNA}={TERRA}", f"{TERRA}={LUNA}"]
    assert campaign.judges_of(chosen) == {HAIKU: LUNA, LUNA: TERRA, TERRA: LUNA}
    with pytest.raises(ValueError, match="its own work"):
        campaign.judges_of([f"{HAIKU}={LUNA}", f"{LUNA}={LUNA}", f"{TERRA}={LUNA}"])
    with pytest.raises(ValueError, match="needs a judge"):
        campaign.judges_of([f"{HAIKU}={LUNA}"])
    with pytest.raises(ValueError, match="does not name"):
        campaign.judges_of([f"{HAIKU}=gpt-5.6-terra"])


def test_a_job_that_cannot_be_verified_leaves_the_others_their_pool(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    request = httpx.Request("GET", "http://stack/run")

    def refused(*_: str) -> list[str]:
        response = httpx.Response(503, request=request)
        raise httpx.HTTPStatusError("503", request=request, response=response)

    monkeypatch.setattr(campaign, "verify", refused)
    with pytest.raises(RuntimeError, match="HTTPStatusError: 503") as caught:
        campaign.safe_verify("t", str(tmp_path))
    assert pickle.loads(pickle.dumps(caught.value)).args == caught.value.args
    assert "HTTPStatusError" in (tmp_path / "verify-error.txt").read_text()
