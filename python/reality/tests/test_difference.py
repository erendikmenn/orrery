"""Differences are computed blind to which side is real, and every one gets a class."""

from typing import Any

from orrery_reality import difference
from orrery_reality.difference import MODEL_VARIANCE, ORRERY_BUG, Row, Rule


def case(kind: str, source: str, layers: dict[str, Any], scenario: str = "s") -> dict[str, Any]:
    return {
        "case": {"kind": kind, "source": source, "scenario": scenario, "channel": "langsmith"},
        "layers": layers,
    }


def row(**changes: Any) -> Row:
    values: dict[str, Any] = {
        "layer": "L0",
        "dimension": "tokens",
        "name": "prompt",
        "item": "",
        "scenario": "s",
        "channel": "langsmith",
        "twin": "t",
        "mock": 7,
        "real": {"m": [9000, 9100]},
    }
    return Row(**{**values, **changes})


def test_equal_values_make_no_row() -> None:
    layers = {"L0": {"tokens": {"prompt": 7, "usage": ["a"]}}}
    rows = difference.compare(
        case("mock", "t", layers), [case("real", "m", layers)], "s", "langsmith", "t"
    )
    assert rows == []


def test_a_scalar_differs_once_and_keeps_every_real_value() -> None:
    mock = case("mock", "t", {"L0": {"tokens": {"prompt": 7}}})
    real = [
        case("real", "m", {"L0": {"tokens": {"prompt": 9000}}}),
        case("real", "m", {"L0": {"tokens": {"prompt": 9100}}}),
        case("real", "n", {"L0": {"tokens": {"prompt": 5}}}),
    ]
    (found,) = difference.compare(mock, real, "s", "langsmith", "t")
    assert found.key == "L0.tokens.prompt"
    assert found.real == {"m": [9000, 9100], "n": [5]}
    assert found.varies_within_a_model
    assert found.direction == "value"


def test_list_members_differ_one_by_one_and_name_their_side() -> None:
    mock = case("mock", "t", {"L0": {"fields": {"post": ["id", "only_mock"]}}})
    real = [case("real", "m", {"L0": {"fields": {"post": ["id", "only_real"]}}})]
    rows = {item.item: item for item in difference.compare(mock, real, "s", "langsmith", "t")}
    assert set(rows) == {"only_mock", "only_real"}
    assert rows["only_mock"].direction == "mock_only"
    assert rows["only_real"].direction == "real_only"
    assert rows["only_real"].key == "L0.fields.post:only_real"


def test_a_member_some_real_runs_lack_is_partial() -> None:
    mock = case("mock", "t", {"L0": {"fields": {"post": ["id"]}}})
    real = [
        case("real", "m", {"L0": {"fields": {"post": ["id"]}}}),
        case("real", "m", {"L0": {"fields": {"post": []}}}),
    ]
    (found,) = difference.compare(mock, real, "s", "langsmith", "t")
    assert found.direction == "partial"
    assert found.real == {"m": [True, False]}


def test_a_mapping_is_compared_member_by_member() -> None:
    mock = case("mock", "t", {"L5": {"shape": {"by_status": {"success": 3}}}})
    real = [case("real", "m", {"L5": {"shape": {"by_status": {"success": 3, "error": 1}}}})]
    (found,) = difference.compare(mock, real, "s", "langsmith", "t")
    assert found.key == "L5.shape.by_status.error"


def test_rows_pair_a_twin_only_with_its_own_scenario_and_channel() -> None:
    layers = {"L0": {"tokens": {"prompt": 1}}}
    cases = [
        case("mock", "t", {"L0": {"tokens": {"prompt": 2}}}),
        case("real", "m", layers),
        case("real", "m", {"L0": {"tokens": {"prompt": 99}}}, scenario="other"),
    ]
    (found,) = difference.rows_of(cases)
    assert found.real == {"m": [1]}


def test_the_first_matching_rule_wins_and_the_rest_stay_unclassified() -> None:
    rules = (
        Rule(r"\.tokens\.", ORRERY_BUG, "first", "why", when=lambda item: item.mock == 7),
        Rule(r"\.tokens\.", MODEL_VARIANCE, "second", "why"),
    )
    rows = [row(), row(mock=8), row(dimension="sizes")]
    found, rest = difference.classify(rows, rules)
    assert [(item.title, len(item.rows)) for item in found] == [("first", 1), ("second", 1)]
    assert [item.dimension for item in rest] == ["sizes"]


def test_a_finding_lists_the_classes_order_and_its_layers() -> None:
    finding = difference.Finding("t", ORRERY_BUG, "why", "fix", rows=[row(), row(layer="L3")])
    value = finding.to_json()
    assert value["layers"] == {"L0": 1, "L3": 1}
    assert value["rows"] == 2


def failing(layer: str, text: str) -> dict[str, Any]:
    return {
        "case": {"source": "m"},
        "layers": {layer: {"oracle": {"verdict": "fail"}}},
        "oracle": {"failures": [[text, 1]]},
    }


def test_a_row_carries_what_the_failed_checks_of_its_layer_said() -> None:
    mock = {"case": {"source": "t"}, "layers": {"L9": {"oracle": {"verdict": "pass"}}}}
    real = [failing("L9", "L9 D3/D4 native query all: "), failing("L3", "L3 stored: /a")]
    rows = difference.compare(mock, real, "s", "native", "t")
    assert [row.failures for row in rows if row.key == "L9.oracle.verdict"] == [
        ("L9 D3/D4 native query all: ",)
    ]


def test_a_miss_is_named_without_its_ids_and_with_its_size() -> None:
    fact = "r6.call.msg_011Cgms9Zj4MTNAKXFDjvEXK.first_token_us"
    assert difference.miss_of({"fact": fact, "expected": 10, "observed": 9}) == (
        "first_token_us off by 1"
    )
    assert difference.miss_of({"fact": "root.status", "expected": "a", "observed": "b"}) == "status"
