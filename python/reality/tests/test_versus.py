"""What a replay's comparison calls a change, and what it refuses to explain."""

from pathlib import Path
from typing import Any

from orrery_reality import versus
from orrery_reality.versus import Cause


def case(verdict: str, value: Any, kind: str = "real") -> dict[str, Any]:
    return {
        "case": {"kind": kind},
        "oracle": {
            "verdict": verdict,
            "layers": {"L3": {verdict: 1}},
            "failures": [["L3 stored", 1]] if verdict == "fail" else [],
        },
        "layers": {"L1": {"timing": {"median_answer_ms": value}}, "L3": {"oracle": {}}},
    }


def test_each_moved_leaf_gets_the_cause_that_matches_it() -> None:
    row = versus.case_rows(case("fail", 1.0), case("pass", 2.0), versus.CAUSES)
    assert row["verdict"] == ["fail", "pass"]
    assert row["layers"]["L3"] == ["fail", "pass"]
    assert row["failures"] == [["L3 stored"], []]
    assert row["leaves"] == [
        {"leaf": "L1.timing.median_answer_ms", "cause": versus.REPLAY, "count": 1}
    ]


def test_a_leaf_no_cause_explains_stays_unexplained() -> None:
    row = versus.case_rows(case("pass", 1.0), case("pass", 2.0), ())
    assert row["leaves"][0]["cause"] == versus.UNEXPLAINED


def test_a_cause_can_speak_for_one_kind_of_case() -> None:
    causes = (Cause("^leaf ", versus.TWIN, "", ("mock",)),)
    assert versus.explain("leaf L0", "mock", causes)[0] == versus.TWIN
    assert versus.explain("leaf L0", "real", causes)[0] == versus.UNEXPLAINED


def test_a_read_is_compared_without_its_ids_or_positions() -> None:
    run = "/runs/0190a3b4-1111-7222-8333-444455556666/native/events/3/name"
    assert versus._id_free(run) == "/runs/<id>/native/events/N/name"


def test_a_read_a_field_was_added_to_is_a_new_field() -> None:
    trace = "0190a3b4-1111-7222-8333-444455556666"
    old = {"trees": {trace: {"runs": [{"id": "a"}]}}}
    new = {
        "trees": {trace: {"runs": [{"id": "a", "cycle": False}]}},
        "listed": [],
        "details_read": 1,
    }
    rows = versus.state_rows(old, new, "real", versus.CAUSES)["reads"]
    assert rows == [{"path": "/trees/<id>/runs/N/cycle", "cause": versus.NEW_FIELD, "count": 1}]


def test_only_floats_that_disagree_are_numbers_that_moved() -> None:
    old = {"a": {"b": [1.5, 2.5]}, "c": "text", "d": 3}
    new = {"a": {"b": [1.5, 2.25]}, "c": "other", "d": 4}
    assert list(versus.moved_numbers(old, new)) == [(2.5, 2.25)]


def test_a_number_is_looked_up_by_value_in_any_spelling(tmp_path: Path) -> None:
    assert [float(token) for token in versus.NUMBER.findall(b'{"a":1e-06,"b":0.50}')] == [
        1e-06,
        0.5,
    ]
    ledger = tmp_path / "empty.jsonl"
    ledger.write_text("")
    assert versus.wire_values(ledger) == set()


def test_totals_count_what_failed_on_each_side() -> None:
    row = {
        "kind": "real",
        "channel": "otel",
        "verdict": ["fail", "pass"],
        "failures": [["x"], []],
        "layers": {"L3": ["fail", "pass"], "L1": ["pass", "pass"]},
        "leaves": [{"leaf": "L3.a", "cause": versus.PRODUCT, "count": 2}],
        "reads": [{"path": "/x", "cause": versus.PRODUCT, "count": 3}],
    }
    totals = versus.totals({"a": row})
    assert totals["by_cause"] == {versus.PRODUCT: 5}
    assert totals["layers"]["real L3"] == {"fail -> pass": 1}
    assert totals["layers"]["real L1"] == {"same": 1}
    assert totals["by_channel"]["real otel"]["failing before"] == 1
    assert totals["by_channel"]["real otel"]["failing after"] == 0


def real_case(verdict: str, failures: list[list[Any]]) -> dict[str, Any]:
    return {
        "case": {"kind": "real"},
        "layers": {"L9": {"oracle": {"verdict": verdict}}},
        "oracle": {"verdict": verdict, "layers": {"L9": {verdict: 1}}, "failures": failures},
    }


def test_a_verdict_our_rule_got_wrong_is_explained_only_if_just_an_order_failed() -> None:
    old = real_case("spec_gap", [])
    order = real_case("fail", [[f"L9 D3/D4 native query all; {versus.ORDER_ONLY}: ", 1]])
    other = real_case("fail", [["L9 D3 native query status: ", 1]])
    assert versus.case_rows(old, order, versus.CAUSES)["leaves"][0]["cause"] == versus.RULE
    assert versus.case_rows(old, other, versus.CAUSES)["leaves"][0]["cause"] == versus.UNEXPLAINED
