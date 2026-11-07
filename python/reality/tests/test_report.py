"""The page says what ran, escapes what it quotes, and admits what did not run."""

import json
from pathlib import Path
from typing import Any

import pytest

from orrery_reality import corpus, difference, matrix, report
from orrery_reality.report import LAYERS


def layers(tokens: int) -> dict[str, Any]:
    return {
        "L0": {
            "transport": {"requests": 1, "operations": 2, "encodings": ["none"]},
            "sizes": {"body_bytes_total": 1000},
            "shape": {"runs": 2},
            "timing": {"trace_span_ms": 12.5},
            "tokens": {"prompt": tokens, "output": 3},
        },
        "L1": {"transport": {"statuses": ["202"], "unacknowledged": 0}},
        "L2": {"transport": {"records": 1, "archived_bytes": 1000}},
        "L3": {
            "shape": {"events": 2, "runs": 2},
            "ordering": {"kinds": ["start"]},
            "fields": {"columns": ["inputs"]},
        },
        "L4": {"offload": {"blobs": 0, "fields": [], "bytes_largest": 0}},
        "L5": {"shape": {"runs": 2, "by_status": {"success": 2}}},
        "L6": {
            "shape": {"run_types": {"llm": 1, "chain": 1}},
            "tokens": {
                "prompt": tokens,
                "completion": 3,
                "with_cost": 0,
                "with_first_token_time": 1,
            },
        },
        "L7": {"null_empty": {"inputs_empty": 0, "outputs_empty": 0}},
        "L8": {"shape": {"traces": 1, "runs": 2, "deepest": 1}, "tokens": {"total": tokens + 3}},
        "L9": {
            "search": {
                "all": 2,
                "roots": 1,
                "failed": 0,
                "model_runs": 1,
                "search_scenario_word": 1,
            }
        },
        "L10": {"shape": {"run_count": 2, "threads": 1}},
        "L11": {"jobs": {"created": 1, "by_status": {"succeeded": 1}}},
        "L12": {"jobs": {"feedback_rows": 1, "outputs_seen_as": {"dict": 1}}},
        "L13": {"metrics": {"accepted": 2}},
        "L14": {"replay": {"same_reads": True, "paths_changed": 0}},
        "L15": {"logs": {"warnings_and_errors": 0, "drops_logged": 0, "payload_text_in_logs": 0}},
    }


@pytest.mark.parametrize("layer", [item[0] for item in LAYERS])
def test_every_layer_has_a_sentence(layer: str) -> None:
    assert report.describe(layer, layers(9000)).strip()


def test_a_big_payload_and_a_replay_difference_are_described() -> None:
    held = layers(1)
    held["L4"]["offload"] = {"blobs": 2, "fields": ["outputs"], "bytes_largest": 70000}
    held["L14"]["replay"] = {"same_reads": False, "paths_changed": 3}
    assert "2 payload(s) moved (outputs), largest 70,000 bytes" in report.describe("L4", held)
    assert "3 read paths differ" in report.describe("L14", held)


def test_values_read_as_presence_or_as_numbers() -> None:
    presence = {"item": "x", "mock": False, "real": {"m": [True, False]}}
    assert report.values_of(presence) == ("absent", "in 1 of 2 real runs")
    number = {"item": "", "mock": 7, "real": {"m": [9000]}}
    assert report.values_of(number) == ("7", "m: 9,000")


def finding(title: str = "<b>t</b>") -> dict[str, Any]:
    return {
        "title": title,
        "class": difference.MOCK_UNREALISTIC,
        "why": "because",
        "fix": "fix it",
        "rows": 1,
        "layers": {"L0": 1},
        "examples": [
            {
                "layer": "L0",
                "name": "prompt",
                "item": "",
                "scenario": "s",
                "channel": "langsmith",
                "twin": "t",
                "mock": 7,
                "real": {"m": [9]},
            }
        ],
        "evidence": ["seen"],
    }


def test_a_finding_escapes_what_it_quotes() -> None:
    page = report.finding_html(finding())
    assert "<b>t</b>" not in page
    assert "&lt;b&gt;t&lt;/b&gt;" in page


def test_a_replay_that_did_not_run_says_so() -> None:
    assert "did not run" in report.proof_html(None, None)
    proof = {"cases": 3, "same_bytes": 3, "same_reads": 3, "same_verdicts": 2}
    assert "not verified" in report.proof_html(proof, None)
    assert "2 of 2" in report.proof_html(proof, {"matching": 2, "fixtures": 2})


def case(kind: str, source: str, label: str, directory: Path, tokens: int) -> dict[str, Any]:
    return {
        "case": {
            "kind": kind,
            "source": source,
            "label": label,
            "scenario": report.STORY_SCENARIO,
            "channel": report.STORY_CHANNEL,
            "repeat": 1,
            "directory": str(directory),
        },
        "layers": layers(tokens),
        "oracle": {"failures": []},
    }


def test_the_page_follows_one_input_and_fails_on_an_unclassified_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    compare = tmp_path / "compare"
    home = compare / "t"
    (home / "cases").mkdir(parents=True)
    (home / "states").mkdir()
    run = tmp_path / "run"
    run.mkdir()
    record = {
        "model_calls": [
            {
                "model": "m",
                "stop_reason": "end_turn",
                "usage": {"prompt_total": 9000, "cache_read": 8000, "output": 3},
            }
        ],
        "tool_calls": [{"name": "Read", "is_error": False, "arguments": {"file_path": "a"}}],
        "started_us": 0,
        "ended_us": 1_000_000,
        "final_text": "a real answer <here>",
    }
    (run / "record.json").write_text(json.dumps(record))
    state = {
        "runs": {
            "a": {
                "native": {
                    "name": "n",
                    "run_type": "llm",
                    "status": "success",
                    "start_time": "2026-11-06T10:00:00Z",
                    "is_root": True,
                }
            }
        }
    }
    real = case("real", report.STORY_MODEL, "real", run, 9000)
    mock = case("mock", report.STORY_TWIN, "mock", run, 7)
    for item in (real, mock):
        label = item["case"]["label"]
        (home / "cases" / f"{label}.json").write_text(json.dumps(item))
        (home / "states" / f"{label}.json").write_text(json.dumps(state))
    index = {"revision": "abc", "finished": "now", "scenarios": ["s"], "stopped": []}
    (home / "index.json").write_text(json.dumps(index))
    monkeypatch.setattr(matrix, "COMPARE", compare)
    monkeypatch.setattr(corpus, "PROOFS", tmp_path / "corpus")
    monkeypatch.setattr(report, "REPORT", tmp_path / "report.html")
    monkeypatch.setattr(report, "SUMMARY", tmp_path / "report.json")
    summary = report.generate("t")
    page = (tmp_path / "report.html").read_text()
    assert "a real answer &lt;here&gt;" in page
    assert "Corpus replay did not run" in page
    assert summary["rows"] > 0
    assert summary["unclassified"] == []
    assert sum(summary["by_class"].values()) == summary["rows"]


def test_a_replay_says_first_that_no_model_ran() -> None:
    index = {
        "replay_of": "field",
        "source_revisions": ["40a6dd0"],
        "revision": "abc1234",
        "judges": {"a": "b"},
    }
    note = report.replay_note(index)
    assert "byte replay, not new model runs" in note
    assert "still pending" in note
    assert "40a6dd0" in note
    assert "abc1234" in note
    assert "b judged a" in note


def test_a_replay_counts_what_its_source_never_verified(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(report.matrix, "COMPARE", tmp_path)
    (tmp_path / "field").mkdir()
    (tmp_path / "field/campaign.log").write_text("t a captured\nt a verified\nt b captured\n")
    index = {
        "replay_of": "field",
        "source_revisions": ["40a6dd0"],
        "revision": "abc1234",
        "jobs": 3,
        "models": ["a", "b", "c"],
        "judges": {"a": "b", "b": "c", "c": "b"},
    }
    note = report.replay_note(index)
    assert "2 of its jobs were never verified" in note
    assert "a judged nothing" in note


def test_a_campaign_that_ran_on_models_has_no_such_note() -> None:
    assert report.replay_note({"revision": "abc1234"}) == ""


def test_what_moved_is_shown_by_channel_and_cause() -> None:
    assert report.versus_html(None) == ""
    totals = {
        "by_channel": {"real otel": {"cases": 3, "failing before": 2, "failing after": 0}},
        "by_cause": {"product fix": 7},
    }
    page = report.versus_html({"source": "field", "cases_compared": 3, "totals": totals})
    assert "What moved since field" in page
    assert "real otel" in page
    assert "product fix: 7 differences" in page
