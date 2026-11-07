"""Real operations are narrowed to the oracle's subset, and every removal is counted."""

from typing import Any
from uuid import UUID

import pytest
from orrery_oracle_live.drivers import Operation
from orrery_oracle_live.normalize import normalize

from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import uuid7
from orrery_oracle.report.trace_report import LayerCheck
from orrery_reality import predict


def envelope(rules: int) -> Envelope:
    workspace = UUID("00000000-0000-4000-8000-000000000001")
    return Envelope(uuid7(1000, 1), 1_000_000, workspace, 20, 1, mapping_rules=rules)


def checker(gaps: dict[str, str]) -> predict.RealChecker:
    instance = predict.RealChecker.__new__(predict.RealChecker)
    instance.gaps = gaps
    instance.gap_hits = predict.Counter()
    instance.checks = []
    return instance


def test_project_name_is_resolved_and_unknown_fields_are_counted() -> None:
    fields: dict[str, Any] = {"id": "a", "session_name": "p", "new_sdk_field": 1, "inputs": {}}
    narrowed, removed = predict.narrow_langsmith(Operation("post", fields), "project-id")
    assert narrowed.fields == {"id": "a", "inputs": {}, "session_id": "project-id"}
    assert removed == ["new_sdk_field", "session_name"]


def test_a_patch_gets_the_project_the_sdk_left_null() -> None:
    fields: dict[str, Any] = {"id": "a", "session_id": None}
    narrowed, removed = predict.narrow_langsmith(Operation("patch", fields), "project-id")
    assert narrowed.fields["session_id"] == "project-id"
    assert removed == []


def test_span_attributes_outside_the_subset_are_listed() -> None:
    span: dict[str, Any] = {
        "attributes": [
            {"key": "a", "value": {"stringValue": "x"}},
            {"key": "b", "value": {"intValue": "1"}},
            {"key": "c", "value": {"doubleValue": 0.5}},
            {"key": "d", "value": {"boolValue": True}},
            {"key": "langsmith.trace.session_id", "value": {"stringValue": "wire-project"}},
        ],
        "status": {},
    }
    narrowed, removed = predict.narrow_span(Operation("span", span), "bridge-project")
    assert [item["key"] for item in narrowed.fields["attributes"]] == [  # type: ignore[index, call-overload, union-attr]
        "a",
        "b",
        "langsmith.trace.session_id",
    ]
    assert "attribute c (doubleValue)" in removed
    assert "attribute d (boolValue)" in removed
    assert "span field status" in removed


def test_a_project_outside_the_span_is_declared_as_resolved_by_the_bridge() -> None:
    narrowed, removed = predict.narrow_span(Operation("span", {"attributes": []}), "p")
    assert narrowed.fields["attributes"] == [
        {"key": "langsmith.trace.session_id", "value": {"stringValue": "p"}}
    ]
    assert "project named outside the span, resolved by the bridge" in removed


@pytest.mark.parametrize(
    ("protocol", "rules"), [("langsmith-multipart", 4), ("otlp-http-protobuf", 5)]
)
def test_a_reviewed_rules_version_reaches_the_oracle_as_the_one_it_models(
    protocol: str, rules: int
) -> None:
    assert predict.as_modeled(envelope(rules), protocol).mapping_rules == 1


@pytest.mark.parametrize(
    ("protocol", "rules"), [("langsmith-multipart", 5), ("otlp-http-json", 6), ("otlp-grpc", 4)]
)
def test_a_rules_version_nobody_read_is_still_refused_by_the_oracle(
    protocol: str, rules: int
) -> None:
    operation = Operation("post", {"id": "x"})
    with pytest.raises(ValueError, match="unsupported mapping rules"):
        normalize(operation, predict.as_modeled(envelope(rules), protocol), 0)


def test_field_of_ignores_row_positions() -> None:
    assert predict.field_of("/3/attributes") == "attributes"
    assert predict.field_of("/outputs/value/x") == "outputs"
    assert predict.field_of("/0") == ""


def test_a_difference_in_an_unmodeled_field_is_a_gap_not_a_pass() -> None:
    instance = checker({"model": "no table"})
    instance.check(3, {"model": None}, {"model": "m"}, "note")
    assert instance.checks[0].status == "spec_gap"
    assert instance.gap_hits["model"] == 1


def test_any_modeled_field_in_the_difference_keeps_the_failure() -> None:
    instance = checker({"model": "no table"})
    instance.check(3, {"model": None, "name": "a"}, {"model": "m", "name": "b"}, "note")
    assert instance.checks[0].status == "fail"


def test_an_error_the_oracle_respelled_is_a_gap_not_a_failure() -> None:
    instance = checker({})
    instance.check(7, {"error": '{"a": [1]}'}, {"error": '{"a":[1]}'}, "detail")
    assert instance.checks[-1].status == "spec_gap"
    assert instance.gap_hits["error"] == 1


@pytest.mark.parametrize(
    ("expected", "observed"),
    [('{"a": 1}', '{"a":2}'), ("plain text", "other text"), ('{"a": 1}', None)],
)
def test_an_error_that_really_differs_stays_a_failure(expected: str, observed: Any) -> None:
    instance = checker({})
    instance.check(7, {"error": expected}, {"error": observed}, "detail")
    assert instance.checks[-1].status == "fail"


def test_a_respelled_error_beside_another_difference_stays_a_failure() -> None:
    instance = checker({})
    expected = {"error": '{"a": 1}', "name": "x"}
    instance.check(7, expected, {"error": '{"a":1}', "name": "y"}, "detail")
    assert instance.checks[-1].status == "fail"


@pytest.mark.parametrize(
    ("expected", "observed", "note"),
    [
        (200, 500, "C1 response status"),
        ("one valid matching archive and envelope", "no archive", "C1/O9 archive"),
        (["a", "b"], ["b", "a"], "D3/D4 native query all"),
        (["a", "b"], ["a"], "D3/D4 native query all"),
        ([{"event_id": "1"}], [], "C3/C4/T2 request rows"),
    ],
)
def test_a_difference_that_names_no_field_is_a_failure_on_otlp(
    expected: Any, observed: Any, note: str
) -> None:
    instance = checker(predict.OTLP_GAPS)
    instance.check(9, expected, observed, note)
    assert instance.checks[0].status == "fail"
    assert instance.gap_hits == {}


def test_the_same_runs_in_another_order_are_named_as_that() -> None:
    instance = checker(predict.OTLP_GAPS)
    instance.check(9, ["a", "b"], ["b", "a"], "D3/D4 native query all")
    assert instance.checks[0].note == f"D3/D4 native query all; {predict.ORDER_ONLY}"


def test_a_run_gone_from_a_list_is_not_called_an_order() -> None:
    instance = checker(predict.OTLP_GAPS)
    instance.check(9, ["a", "b"], ["a", "c"], "D3/D4 native query all")
    assert predict.ORDER_ONLY not in instance.checks[0].note


def test_thread_membership_is_a_gap_where_thread_id_is_one() -> None:
    instance = checker(predict.OTLP_GAPS)
    instance.check(10, ["t"], [], "D5 thread membership", list_of="thread_id")
    assert instance.checks[0].status == "spec_gap"
    assert instance.gap_hits["thread_id"] == 1


def test_thread_membership_fails_where_thread_id_is_modeled() -> None:
    instance = checker(predict.LANGSMITH_GAPS)
    instance.check(10, ["t"], [], "D5 thread membership", list_of="thread_id")
    assert instance.checks[0].status == "fail"


def test_no_gap_table_excuses_a_path_with_no_field() -> None:
    assert "" not in predict.OTLP_GAPS
    assert "" not in predict.LANGSMITH_GAPS


def test_agreement_is_a_pass() -> None:
    instance = checker({})
    instance.check(3, {"a": 1}, {"a": 1}, "note")
    assert isinstance(instance.checks[0], LayerCheck)
    assert instance.checks[0].status == "pass"


def test_the_oracle_gap_tables_name_a_reason_for_every_field() -> None:
    for table in (predict.LANGSMITH_GAPS, predict.OTLP_GAPS):
        assert all(reason.strip() for reason in table.values())
