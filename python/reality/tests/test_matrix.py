"""The stages of a comparison that need no stack."""

import json
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pytest
from orrery_oracle_live.drivers import Operation, langsmith

from orrery_oracle.ledger import answer_record, encode, request_record
from orrery_reality import matrix, profile
from orrery_reality.scenario import SCENARIOS

START_US = int(datetime(2026, 11, 6, 10, 20, tzinfo=UTC).timestamp() * 1_000_000)


def test_every_scenario_has_a_search_word_from_its_own_prompt() -> None:
    assert set(matrix.SEARCH_TERM) == set(SCENARIOS)
    for name, word in matrix.SEARCH_TERM.items():
        assert word in SCENARIOS[name].prompt


def test_the_probe_evaluator_compiles_and_reads_outputs() -> None:
    scope: dict[str, Any] = {}
    exec(matrix.EVALUATOR_SOURCE, scope)
    assert scope["evaluate"]({"outputs": {"a": 1}}, None)["score"] is True
    assert scope["evaluate"]({"outputs": None}, None) == {
        "key": matrix.FEEDBACK_KEY,
        "score": False,
        "comment": "NoneType",
    }


def test_log_check_counts_only_the_lines_of_a_case(tmp_path: Path) -> None:
    run = "01a1b01c-869b-7134-8d34-ed178c48d701"
    operation = Operation(
        "post", {"id": run, "trace_id": run, "start_time": "2026-11-06T10:00:00Z"}
    )
    request = langsmith([operation], "batch")
    record = request_record(
        "11111111-1111-4111-8111-111111111111",
        1,
        method=request.method,
        path=request.path,
        body=request.body,
        sent_at_us=START_US,
        protocol=request.protocol,
        workspace="w",
        scenario="s",
        headers=request.headers,
    )
    answer = answer_record(
        "11111111-1111-4111-8111-111111111111",
        1,
        status=202,
        acked_at_us=START_US + 1_000_000,
        body={},
    )
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text(encode([record, answer]), encoding="utf-8")
    assert profile.sends(ledger)[0].row["status"] == 202
    log = tmp_path / "server.log"
    inside = {
        "timestamp": "2026-11-06T10:20:00.500000Z",
        "level": "WARN",
        "fields": {"message": "calc.py was dropped"},
    }
    outside = {**inside, "timestamp": "2026-11-06T10:25:00.000000Z", "level": "ERROR"}
    log.write_text(
        "worker text\n" + json.dumps(inside) + "\n" + json.dumps(outside) + "\n", encoding="utf-8"
    )
    item: dict[str, Any] = {"case": {"ledger": str(ledger)}, "layers": {}}
    matrix.log_check([item], log)
    assert item["log_window_lines"] == 1
    assert item["layers"]["L15"]["logs"] == {
        "warnings_and_errors": 1,
        "drops_logged": 1,
        "payload_text_in_logs": 1,
    }


def test_a_rule_made_before_a_restart_is_not_made_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    made: list[str] = []

    def probe(_: Any, case: dict[str, Any]) -> str:
        made.append(case["label"])
        return "rule-" + case["label"]

    monkeypatch.setattr(matrix, "probe_rule", probe)
    kept = tmp_path / "rules.json"
    cases = [{"case": {"label": "a"}}, {"case": {"label": "b"}}]
    assert matrix.probe_rules(None, cases[:1], kept) == {"a": "rule-a"}  # type: ignore[arg-type]
    rules = matrix.probe_rules(None, cases, kept)  # type: ignore[arg-type]
    assert rules == {"a": "rule-a", "b": "rule-b"}
    assert made == ["a", "b"]


def stamp(moment: datetime) -> str:
    return moment.isoformat().replace("+00:00", "Z")


def log_line(moment: datetime, level: str, message: str) -> str:
    fields = {"message": message}
    return json.dumps({"timestamp": stamp(moment), "level": level, "fields": fields})


def test_a_campaign_is_checked_over_its_whole_log_and_not_only_its_sends(tmp_path: Path) -> None:
    start = datetime(2026, 11, 7, 1, tzinfo=UTC)
    during = datetime(2026, 11, 7, 2, tzinfo=UTC)
    later = datetime(2026, 11, 7, 4, tzinfo=UTC)
    log = tmp_path / "server.log"
    log.write_text(
        "\n".join(
            [
                log_line(start.replace(hour=0), "WARN", "before the campaign"),
                log_line(during, "WARN", "the trace store is unavailable"),
                "a worker line about calc.py",
                "ERROR in a worker",
                log_line(during, "INFO", "fine"),
                log_line(later, "ERROR", "after the campaign"),
                "a worker line after it",
            ]
        )
        + "\n"
    )
    window = matrix.log_window(
        (log,),
        matrix.moment_of({"timestamp": stamp(start)}),
        matrix.moment_of({"timestamp": stamp(later.replace(hour=3))}),
    )
    assert window["lines"] == 2
    assert window["plain_lines"] == 2
    assert window["by_message"] == {
        "WARN: the trace store is unavailable": 1,
        "plain: ERROR": 1,
    }
    assert window["warnings_and_errors"] == 2
    assert window["payload_text_in_logs"] == {"calc.py": 1}
