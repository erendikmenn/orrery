"""Each kind of difference lands in the class its evidence supports."""

from typing import Any

import pytest

from orrery_reality import difference, findings
from orrery_reality.difference import (
    CONTRACT_GAP,
    MOCK_UNREALISTIC,
    MODEL_VARIANCE,
    ORRERY_BUG,
    Row,
)


def row(key: str, twin: str, mock: Any, real: dict[str, list[Any]], item: str = "") -> Row:
    layer, dimension, name = key.split(".", 2)
    in_mock = bool(mock) if item else False
    hits = [hit for values in real.values() for hit in values]
    return Row(
        layer,
        dimension,
        name,
        item,
        "fix-calc",
        "native" if twin == "lab-raw-otel" else "langsmith",
        twin,
        mock,
        real,
        real_only=bool(item) and not in_mock,
        mock_only=bool(item) and in_mock and not any(hits),
    )


def classify(item: Row) -> tuple[str, str]:
    found, rest = difference.classify([item], findings.RULES)
    assert rest == []
    return found[0].klass, found[0].title


def test_a_real_failure_at_a_layer_is_the_number_bug() -> None:
    item = row("L3.oracle.verdict", "e2e-langsmith", "pass", {"m": ["fail", "fail"]})
    assert classify(item)[0] == ORRERY_BUG


def test_a_mock_failure_alone_is_the_spelling_gap() -> None:
    item = row("L3.oracle.verdict", "oracle-multipart", "fail", {"m": ["spec_gap"]})
    assert classify(item) == (CONTRACT_GAP, "G2: the same number, spelled differently")


def test_a_ground_truth_miss_is_a_bug() -> None:
    item = row("L6.truth.facts_missed", "e2e-otlp", 0, {"m": [0, 1]})
    assert classify(item)[0] == ORRERY_BUG


def test_tokens_that_never_reach_a_rollup_are_the_contract_gap() -> None:
    item = row("L6.tokens.prompt", "lab-raw-otel", 14, {"m": [0, 0]})
    assert classify(item)[1].startswith("RL-003")


def test_an_email_on_a_span_is_a_decision_to_make() -> None:
    item = row("L0.fields.attributes", "lab-raw-otel", False, {"m": [True]}, item="user.email")
    assert classify(item) == (
        CONTRACT_GAP,
        "RL-010: a real exporter sends who you are, and orrery stores it",
    )


def test_a_mock_inside_the_real_range_is_variance_and_outside_it_is_not() -> None:
    inside = row("L0.shape.runs", "e2e-langsmith", 7, {"m": [5, 9]})
    assert classify(inside)[0] == MODEL_VARIANCE
    outside = row("L0.tokens.prompt", "e2e-langsmith", 21, {"m": [9000, 12000]})
    assert classify(outside) == (MOCK_UNREALISTIC, "Token counts are hundreds of times too small")


def test_a_stable_real_value_is_never_variance() -> None:
    stable = row("L0.nesting.deepest_value", "e2e-langsmith", 3, {"m": [5, 5], "n": [5, 5]})
    assert classify(stable)[0] == MOCK_UNREALISTIC


@pytest.mark.parametrize(
    ("low", "mock", "expected"),
    [(1000, 300, True), (1000, 100, False), (0, 3, True)],
)
def test_variance_allows_a_factor_around_the_real_range(
    low: int, mock: int, expected: bool
) -> None:
    item = row("L0.sizes.body_bytes_total", "e2e-otlp", mock, {"m": [low, low + 10]})
    assert findings.varies(item) is expected


def test_an_unknown_kind_of_difference_stays_unclassified() -> None:
    item = row("L0.brand_new.value", "e2e-otlp", 1, {"m": [2, 2]})
    found, rest = difference.classify([item], findings.RULES)
    assert found == []
    assert rest == [item]
