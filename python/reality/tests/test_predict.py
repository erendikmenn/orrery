"""Real operations are narrowed to the oracle's subset, and every removal is counted."""

from typing import Any

from orrery_oracle_live.drivers import Operation

from orrery_oracle.report.trace_report import LayerCheck
from orrery_reality import predict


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


def test_agreement_is_a_pass() -> None:
    instance = checker({})
    instance.check(3, {"a": 1}, {"a": 1}, "note")
    assert isinstance(instance.checks[0], LayerCheck)
    assert instance.checks[0].status == "pass"


def test_the_oracle_gap_tables_name_a_reason_for_every_field() -> None:
    for table in (predict.LANGSMITH_GAPS, predict.OTLP_GAPS):
        assert all(reason.strip() for reason in table.values())
