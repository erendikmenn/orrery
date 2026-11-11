"""Each kind of difference lands in the class its evidence supports."""

from dataclasses import replace
from typing import Any

import pytest

from orrery_reality import difference, findings
from orrery_reality.difference import (
    CONTRACT_GAP,
    MOCK_UNREALISTIC,
    MODEL_VARIANCE,
    ORDER_ONLY,
    ORRERY_BUG,
    Row,
)


def row(
    key: str,
    twin: str,
    mock: Any,
    real: dict[str, list[Any]],
    item: str = "",
    failures: tuple[str, ...] = (),
) -> Row:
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
        failures=failures,
    )


def classify(item: Row) -> tuple[str, str]:
    found, rest = difference.classify([item], findings.RULES)
    assert rest == []
    return found[0].klass, found[0].title


def test_a_real_failure_at_a_layer_is_the_number_bug() -> None:
    said = ("L3 C3/C4 raw event conservation: /outputs,/total_cost",)
    item = row("L3.oracle.verdict", "e2e-langsmith", "pass", {"m": ["fail", "fail"]}, "", said)
    assert classify(item) == (
        ORRERY_BUG,
        "RL-001: a number in a payload changes value on the way in",
    )


def test_a_mock_failure_alone_is_the_spelling_gap() -> None:
    item = row("L3.oracle.verdict", "oracle-multipart", "fail", {"m": ["spec_gap"]})
    assert classify(item) == (CONTRACT_GAP, "G2: the same number, spelled differently")


def test_a_first_token_a_microsecond_early_is_a_gap_in_the_contract() -> None:
    said = ("first_token_us off by 1",)
    item = row("L6.truth.facts_missed", "e2e-otlp", 0, {"m": [0, 1]}, "", said)
    assert classify(item)[0] == CONTRACT_GAP


@pytest.mark.parametrize(
    "said", [(), ("first_token_us off by 2",), ("first_token_us off by 1", "total_tokens off by 5")]
)
def test_a_ground_truth_miss_of_any_other_kind_stays_unclassified(said: tuple[str, ...]) -> None:
    item = row("L6.truth.facts_missed", "e2e-otlp", 0, {"m": [0, 1]}, "", said)
    assert difference.classify([item], findings.RULES)[1] == [item]


@pytest.mark.parametrize(
    ("key", "mock", "real", "item"),
    [
        ("L6.tokens.prompt", 14, {"m": [0, 0]}, ""),
        ("L9.search.model_runs", 1, {"m": [0], "n": [0]}, ""),
        ("L6.shape.run_types.llm", 2, {"m": [None, None]}, ""),
        ("L6.fields.keys_llm", True, {"m": [False, False]}, "prompt_tokens"),
    ],
)
def test_tokens_that_never_reach_a_rollup_are_the_contract_gap(
    key: str, mock: Any, real: dict[str, list[Any]], item: str
) -> None:
    """A campaign captured before OTLP mapping rules 7: no real model run, no token."""
    assert classify(row(key, "lab-raw-otel", mock, real, item))[1].startswith("RL-003")


@pytest.mark.parametrize(
    ("key", "mock", "real", "item"),
    [
        ("L6.tokens.prompt", 14, {"m": [12_813, 9_400]}, ""),
        ("L8.tokens.total", 21, {"m": [40_120], "n": [38_004]}, ""),
        ("L9.search.model_runs", 1, {"m": [3, 3]}, ""),
        ("L6.shape.run_types.llm", 2, {"m": [3, 4]}, ""),
        ("L6.fields.keys_llm", True, {"m": [False, False]}, "inputs"),
        ("L0.fields.attributes", True, {"m": [False]}, "gen_ai.operation.name"),
        ("L0.tokens.prompt", 14, {"m": [12_813, 12_813]}, ""),
    ],
)
def test_a_native_difference_once_model_runs_exist_is_not_rl_003(
    key: str, mock: Any, real: dict[str, list[Any]], item: str
) -> None:
    """RL-003 is resolved by mapping rules 7: a later token, run or wire difference on the
    native channel is explained by another rule or by none, never as RL-003."""
    found, _ = difference.classify([row(key, "lab-raw-otel", mock, real, item)], findings.RULES)
    assert not any(finding.title.startswith("RL-003") for finding in found)


def test_the_wire_vocabulary_of_a_real_exporter_is_not_rl_003() -> None:
    item = row(
        "L0.fields.attributes", "lab-raw-otel", True, {"m": [False]}, "gen_ai.operation.name"
    )
    assert classify(item) == (MOCK_UNREALISTIC, "A real exporter speaks its own vocabulary")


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


def test_a_real_failure_of_the_runs_query_is_the_tie_order_bug() -> None:
    said = (f"L9 D3/D4 native query all; {ORDER_ONLY}: ",)
    item = row("L9.oracle.verdict", "lab-raw-otel", "pass", {"m": ["fail"]}, "", said)
    klass, title = classify(item)
    assert klass == ORRERY_BUG
    assert title.startswith("RL-013")


@pytest.mark.parametrize(
    ("key", "said"),
    [
        ("L9.oracle.verdict", ("L9 D3/D4 native query all: ",)),
        ("L9.oracle.verdict", ("L9 D3 native query status: ",)),
        ("L3.oracle.verdict", ("L3 C3/C4/T2 request rows: /seq",)),
        ("L1.oracle.verdict", ("L1 C1 response status: ",)),
        ("L5.oracle.verdict", ()),
    ],
)
def test_a_real_failure_no_rule_speaks_for_stays_unclassified(
    key: str, said: tuple[str, ...]
) -> None:
    item = row(key, "e2e-langsmith", "pass", {"m": ["fail"]}, "", said)
    assert difference.classify([item], findings.RULES)[1] == [item]


@pytest.mark.parametrize("scenario", ["kill-in-tool", "bad-schema", "burst", "subagent"])
@pytest.mark.parametrize(
    ("key", "real"),
    [
        ("L3.oracle.verdict", ["fail"]),
        ("L14.replay.same_reads", [False]),
        ("L15.logs.warnings_and_errors", [2]),
        ("L15.logs.payload_text_in_logs", [1]),
    ],
)
def test_a_category_rule_never_explains_a_failure(scenario: str, key: str, real: list[Any]) -> None:
    item = replace(row(key, "e2e-langsmith", 0, {"m": real}), scenario=scenario)
    assert difference.classify([item], findings.RULES)[1] == [item]


def test_a_varying_failure_is_not_variance() -> None:
    item = row("L14.replay.same_reads", "e2e-langsmith", True, {"m": [True, False]})
    assert findings.varies(item)
    assert difference.classify([item], findings.RULES)[1] == [item]


@pytest.mark.parametrize("layer", ["L3", "L5", "L6", "L7"])
def test_a_family_whose_metadata_fails_the_oracle_is_a_new_finding(layer: str) -> None:
    """RL-012 is fixed: a parent-child root that loses its metadata again is unexplained."""
    said = (f"{layer} V1 runs_merged: /metadata/revision_id",)
    item = replace(
        row(f"{layer}.oracle.verdict", "e2e-langsmith", "pass", {"m": ["fail"]}, "", said),
        scenario="parent-child",
    )
    assert difference.classify([item], findings.RULES)[1] == [item]


@pytest.mark.parametrize(
    ("channel", "title"), [("otel", "RL-015"), ("native", "RL-015"), ("langsmith", "No fixture")]
)
def test_only_a_channel_that_loses_a_killed_root_is_the_root_gap(channel: str, title: str) -> None:
    item = replace(
        row("L9.search.roots", "e2e-otlp", 1, {"m": [0, 0]}),
        scenario="kill-in-tool",
        channel=channel,
    )
    assert classify(item)[1].startswith(title)


@pytest.mark.parametrize(
    ("scenario", "title"),
    [
        ("kill-in-tool", "No fixture leaves a run open"),
        ("bad-schema", "No fixture ends a run before it reached a model"),
        ("turns-edit", "Fixtures send one trace, real work sends several"),
        ("burst", "Fixtures send one trace, real work sends several"),
        ("subagent", "Fixtures have no sub-agents"),
    ],
)
def test_a_kind_of_work_no_fixture_has_says_so(scenario: str, title: str) -> None:
    item = replace(row("L0.unmatched.thing", "e2e-langsmith", 1, {"m": [2, 2]}), scenario=scenario)
    assert classify(item) == (MOCK_UNREALISTIC, title)


@pytest.mark.parametrize(
    "key", ["L13.metrics.operations", "L14.replay.runs_listed", "L14.replay.details_read"]
)
def test_a_fixed_size_against_a_size_the_model_chose_is_the_plan(key: str) -> None:
    item = row(key, "oracle-multipart", 6, {"m": [9, 9]})
    assert classify(item) == (
        MOCK_UNREALISTIC,
        "A fixture's size is set by its plan, real work's by the model",
    )


@pytest.mark.parametrize("twin", ["e2e-langsmith", "recorded-langsmith"])
def test_every_twin_on_the_real_sdk_has_its_two_wire_shapes(twin: str) -> None:
    item = row("L0.transport.encodings", twin, True, {"m": [False]}, item="zstd")
    assert classify(item) == (
        MODEL_VARIANCE,
        "The LangSmith SDK has two wire shapes and picks one by a race",
    )


def test_an_unknown_kind_of_difference_stays_unclassified() -> None:
    item = row("L0.brand_new.value", "e2e-otlp", 1, {"m": [2, 2]})
    found, rest = difference.classify([item], findings.RULES)
    assert found == []
    assert rest == [item]
