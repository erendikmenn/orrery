"""Real operations are narrowed to the oracle's subset, and every removal is counted."""

import base64
import json
from dataclasses import replace
from types import SimpleNamespace
from typing import Any
from uuid import UUID

import pytest
from orrery_oracle_live.drivers import Operation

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


def test_narrowing_keeps_a_spans_instrumentation_scope() -> None:
    """Data-model 4.2 rule 7 reads the scope, so narrowing must not drop it."""
    op = Operation("span", {"attributes": []}, "com.anthropic.claude_code.tracing")
    narrowed, _ = predict.narrow_span(op, "p")
    assert narrowed.scope == "com.anthropic.claude_code.tracing"


def test_a_project_outside_the_span_is_declared_as_resolved_by_the_bridge() -> None:
    narrowed, removed = predict.narrow_span(Operation("span", {"attributes": []}), "p")
    assert narrowed.fields["attributes"] == [
        {"key": "langsmith.trace.session_id", "value": {"stringValue": "p"}}
    ]
    assert "project named outside the span, resolved by the bridge" in removed


def delivered(protocol: str, rules: int, row: dict[str, Any]) -> predict.RealChecker:
    """One recorded send, read back from an archive at this mapping-rules version."""
    stored = envelope(rules)
    instance = checker({})
    instance.unmodeled = predict.Counter()
    instance.predictions = []
    instance.touched = set()
    instance.first_us = instance.last_us = None
    instance.probes = SimpleNamespace(  # type: ignore[assignment]
        archive=lambda *_: SimpleNamespace(
            envelope=replace(stored, seq_count=1),
            protocol=protocol,
            path=row["path"],
            content_encoding=None,
        ),
        clickhouse=lambda *_, **__: [],
    )
    narrow = predict.narrow_span if protocol.startswith("otlp") else predict.narrow_langsmith
    sent = {**row, "protocol": protocol, "method": "POST", "status": 202, "headers": {}}
    instance.deliver(
        {**sent, "sent_at_us": 1_000_000, "acked_at_us": 1_000_001},
        str(stored.workspace_id),
        "00000000-0000-4000-8000-000000000002",
        narrow,
    )
    return instance


def recorded(path: str, body: dict[str, Any]) -> dict[str, Any]:
    return {"path": path, "body_b64": base64.b64encode(json.dumps(body).encode()).decode()}


RUN = recorded(
    "/runs",
    {
        "id": "00000000-0000-4000-8000-000000000003",
        "trace_id": "00000000-0000-4000-8000-000000000003",
        "dotted_order": "19700101T000001000000Z00000000-0000-4000-8000-000000000003",
        "name": "run",
        "run_type": "chain",
        "start_time": "1970-01-01T00:00:01Z",
    },
)
SPAN = recorded(
    "/v1/traces",
    {
        "resourceSpans": [
            {
                "scopeSpans": [
                    {
                        "spans": [
                            {
                                "traceId": "0" * 31 + "1",
                                "spanId": "0" * 15 + "1",
                                "name": "span",
                                "startTimeUnixNano": "1000000000",
                                "endTimeUnixNano": "2000000000",
                            }
                        ]
                    }
                ]
            }
        ]
    },
)


@pytest.mark.parametrize(
    ("protocol", "rules", "row"),
    [("langsmith-run", 5, RUN), ("otlp-http-json", 7, SPAN)],
    ids=("langsmith", "otlp"),
)
def test_a_reviewed_rules_version_reaches_the_oracle_as_it_was_archived(
    protocol: str, rules: int, row: dict[str, Any]
) -> None:
    instance = delivered(protocol, rules, row)
    assert len(instance.predictions) == 1
    archive = next(check for check in instance.checks if check.layer == 2)
    assert archive.status == "pass"


def claude_call(scope: str) -> dict[str, Any]:
    """One Claude Code model call as its native export sends it, under `scope`."""
    counts = {
        "input_tokens": 2,
        "output_tokens": 205,
        "cache_read_tokens": 1577,
        "cache_creation_tokens": 329,
    }
    span = {
        "traceId": "0" * 31 + "1",
        "spanId": "0" * 15 + "1",
        "name": "claude_code.llm_request",
        "startTimeUnixNano": "1000000000",
        "endTimeUnixNano": "2000000000",
        "attributes": [
            {"key": "span.type", "value": {"stringValue": "llm_request"}},
            *({"key": key, "value": {"intValue": str(value)}} for key, value in counts.items()),
        ],
    }
    return recorded(
        "/v1/traces",
        {"resourceSpans": [{"scopeSpans": [{"scope": {"name": scope}, "spans": [span]}]}]},
    )


@pytest.mark.parametrize(
    ("scope", "expected"),
    [
        ("com.anthropic.claude_code.tracing", ("llm", 1908, 205, 2113)),
        ("claude_code", ("chain", None, None, None)),
    ],
    ids=("claude-code", "other-scope"),
)
def test_a_recorded_claude_code_call_reaches_the_oracle_with_its_scope(
    scope: str, expected: tuple[Any, ...]
) -> None:
    """Rule 7 recognizes the call only in its own scope, which comes from the request."""
    values = delivered("otlp-http-json", 7, claude_call(scope)).predictions[0].event.values
    names = ("run_type", "prompt_tokens", "completion_tokens", "total_tokens")
    assert tuple(values.get(name) for name in names) == expected


@pytest.mark.parametrize(
    ("protocol", "rules", "row"),
    [
        ("langsmith-run", 1, RUN),
        ("langsmith-run", 4, RUN),
        ("langsmith-run", 6, RUN),
        ("otlp-http-json", 1, SPAN),
        ("otlp-http-json", 4, SPAN),
        ("otlp-http-json", 6, SPAN),
        ("otlp-http-json", 8, SPAN),
    ],
    ids=("langsmith-1", "langsmith-4", "langsmith-6", "otlp-1", "otlp-4", "otlp-6", "otlp-8"),
)
def test_a_rules_version_nobody_read_is_still_refused_by_the_oracle(
    protocol: str, rules: int, row: dict[str, Any]
) -> None:
    with pytest.raises(ValueError, match="unsupported mapping rules"):
        delivered(protocol, rules, row)


def test_field_of_ignores_row_positions() -> None:
    assert predict.field_of("/3/attributes") == "attributes"
    assert predict.field_of("/outputs/value/x") == "outputs"
    assert predict.field_of("/0") == ""


def test_a_difference_in_an_unmodeled_field_is_a_gap_not_a_pass() -> None:
    instance = checker({"model": "no table"})
    instance.check(3, {"model": None}, {"model": "m"}, "note")
    assert instance.checks[0].status == "spec_gap"
    assert instance.gap_hits["model"] == 1


MODELED_ON_OTLP = ("run_type", "prompt_tokens", "completion_tokens", "total_tokens")


@pytest.mark.parametrize("field", MODELED_ON_OTLP)
def test_a_run_type_or_token_rollup_difference_on_otlp_is_a_failure(field: str) -> None:
    """The live normalizer models run types and token rollups (data-model 4.2 rules 1, 3, 6
    and 7, section 9), so a difference there is not excused as a gap."""
    instance = checker(predict.OTLP_GAPS)
    instance.check(6, {field: "llm"}, {field: "chain"}, "K3 rollup")
    assert instance.checks[0].status == "fail"
    assert instance.gap_hits == {}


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
