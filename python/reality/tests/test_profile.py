"""A layer profile says what the bytes and reads held, the same way for any producer."""

import json
from pathlib import Path
from typing import Any

import pytest
from orrery_oracle_live.drivers import Operation, langsmith, otlp

from orrery_oracle.ledger import encode, request_record
from orrery_reality import profile, recorder, snapshot
from orrery_reality.budget import ROOT


def ledger_of(path: Path, operations: list[Operation], transport: Any = "batch") -> Path:
    request = langsmith(operations, transport)
    record = request_record(
        "11111111-1111-4111-8111-111111111111",
        1,
        method=request.method,
        path=request.path,
        body=request.body,
        sent_at_us=1_000,
        protocol=request.protocol,
        workspace="w",
        scenario="s",
        headers=request.headers,
    )
    path.write_text(encode([record]), encoding="utf-8")
    return path


def test_tally_counts_emptiness_characters_and_json_inside_strings() -> None:
    stats = profile.tally(
        [{"a": None, "b": "", "c": [], "d": {}, "e": 0, "f": "ığ\U0001f600"}, '{"x": {"y": [1]}}']
    )
    assert stats["nulls"] == 1
    assert stats["empty_strings"] == 1
    assert stats["empty_lists"] == 1
    assert stats["empty_objects"] == 1
    assert stats["zero_numbers"] == 1
    assert stats["non_ascii_chars"] == 3
    assert stats["astral_chars"] == 1
    assert stats["deepest"] == 3


def test_attribute_values_keep_their_types() -> None:
    assert profile.attribute_value({"intValue": "7"}) == 7
    assert profile.attribute_value({"boolValue": False}) is False
    assert profile.attribute_value({"doubleValue": 1.5}) == 1.5
    array = {"arrayValue": {"values": [{"stringValue": "stop"}]}}
    assert profile.attribute_value(array) == ["stop"]
    assert profile.attribute_value({}) is None


def test_wire_profile_reads_a_tree_and_its_usage(tmp_path: Path) -> None:
    root = "01a1b01c-869b-7134-8d34-ed178c48d701"
    child = "01a1b01c-869b-7134-8d34-ed178c48d702"
    usage = {"usage_metadata": {"input_tokens": 3, "output_tokens": 5}}
    operations = [
        Operation(
            "post",
            {
                "id": root,
                "trace_id": root,
                "start_time": "2026-11-06T10:00:00.000000Z",
                "inputs": {"text": "ığ"},
            },
        ),
        Operation(
            "post",
            {
                "id": child,
                "trace_id": root,
                "parent_run_id": root,
                "start_time": "2026-11-06T10:00:00.250000Z",
                "end_time": "2026-11-06T10:00:01.000000Z",
                "outputs": usage,
            },
        ),
    ]
    layers = profile.wire(ledger_of(tmp_path / "ledger.jsonl", operations))
    zero = layers["L0"]
    assert zero["shape"] == {"runs": 2, "roots": 1, "orphans": 0, "deepest": 1, "widest": 1}
    assert zero["tokens"]["prompt"] == 3
    assert zero["tokens"]["output"] == 5
    assert zero["tokens"]["usage_fields"] == ["input_tokens", "output_tokens"]
    assert zero["unicode"]["non_ascii_chars"] == 2
    assert zero["timing"]["smallest_start_gap_us"] == 250_000
    assert zero["timing"]["open_runs"] == 1
    assert zero["ordering"]["sent_in_start_order"] is True
    assert layers["L1"]["transport"]["statuses"] == ["None"]


def test_a_child_sent_before_its_parent_is_counted(tmp_path: Path) -> None:
    span = {
        "traceId": "01a1b01c869b71348d34ed178c48d701",
        "spanId": "1111111111111111",
        "parentSpanId": "2222222222222222",
        "name": "child",
        "startTimeUnixNano": "2000",
        "endTimeUnixNano": "3000",
    }
    parent = {**span, "spanId": "2222222222222222", "name": "root", "startTimeUnixNano": "1000"}
    parent.pop("parentSpanId")
    request = otlp([span, parent], protobuf=False)
    record = request_record(
        "11111111-1111-4111-8111-111111111111",
        1,
        method=request.method,
        path=request.path,
        body=request.body,
        sent_at_us=1,
        protocol=request.protocol,
        workspace="w",
        scenario="s",
        headers=request.headers,
    )
    path = tmp_path / "ledger.jsonl"
    path.write_text(encode([record]), encoding="utf-8")
    zero = profile.wire(path)["L0"]
    assert zero["ordering"]["child_sent_before_parent"] == 1
    assert zero["ordering"]["sent_in_start_order"] is False
    assert profile.trace_ids(path) == ["01a1b01c-869b-7134-8d34-ed178c48d701"]


def test_read_profile_counts_what_the_api_said() -> None:
    llm = {
        "run_type": "llm",
        "status": "success",
        "prompt_tokens": 9,
        "completion_tokens": 2,
        "total_cost": 0.5,
        "first_token_time": "2026-11-06T10:00:00Z",
        "outputs": {"offloaded": True, "preview": "x"},
    }
    tool = {"run_type": "tool", "status": "error", "error_preview": "boom"}
    state: dict[str, Any] = {
        "runs": {
            "a": {"native": llm, "langsmith": {"run_type": "llm", "inputs": {"x": 1}}},
            "b": {"native": tool, "langsmith": {"run_type": "tool", "inputs": {}}},
        },
        "trees": {"t": {"run_count": 2, "total_tokens": 11, "runs": [{"depth": 1}]}},
        "stats": {"totals": {"run_count": 1, "total_cost": None}},
        "threads": {"items": [{}]},
        "queries": {"all": 2},
    }
    layers = profile.read(state)
    assert layers["L6"]["tokens"]["prompt"] == 9
    assert layers["L6"]["tokens"]["with_first_token_time"] == 1
    assert layers["L6"]["offload"] == {"outputs_offloaded": 1}
    assert layers["L6"]["errors"]["error_previews"] == 1
    assert layers["L7"]["null_empty"]["inputs_empty"] == 1
    assert layers["L8"]["tokens"]["total"] == 11
    assert layers["L9"]["search"] == {"all": 2}
    assert layers["L10"]["fields"]["stats"] == ["run_count"]
    assert layers["L10"]["shape"]["threads"] == 1


def test_the_oracle_verdict_is_the_worst_of_a_layer() -> None:
    oracle = {"layers": {"L3": {"pass": 3, "fail": 1}, "L4": {"unchecked": 1}}}
    report = {"layers": [{"layer": "L13", "observed": {"accepted": 7}}]}
    layers = profile.judged({"L13": {}}, oracle, report)
    assert layers["L3"]["oracle"] == {"verdict": "fail"}
    assert layers["L4"]["oracle"] == {"verdict": "unchecked"}
    assert layers["L13"]["metrics"] == {"accepted": 7}


def test_canonical_drops_only_receive_time_values_and_the_workspace_id() -> None:
    value = {"last_received_at": "t", "start_time": "s", "note": "in ws-1", "items": [{"seq": 1}]}
    assert snapshot.canonical(value, "ws-1") == {
        "items": [{}],
        "note": "in <workspace>",
        "start_time": "s",
    }


@pytest.mark.parametrize(
    ("left", "right", "paths"),
    [
        ({"a": 1}, {"a": 1}, []),
        ({"a": 1}, {"a": 2}, ["/a"]),
        ({"a": [1, 2]}, {"a": [1, 3]}, ["/a/1"]),
        ({"a": [1]}, {"a": [1, 2]}, ["/a/length"]),
        ({"a": 1}, {"b": 1}, ["/a", "/b"]),
    ],
)
def test_snapshot_differences_are_pointers(left: Any, right: Any, paths: list[str]) -> None:
    assert snapshot.differences(left, right) == paths


def test_a_digest_ignores_key_order() -> None:
    assert snapshot.digest(json.loads('{"a":1,"b":2}')) == snapshot.digest({"b": 2, "a": 1})


NATIVE_FIXTURES = ROOT / "crates/orrery-ingest/fixtures/otlp"


@pytest.mark.parametrize(
    ("name", "prompt", "output"),
    [("claude-code", 1_908 + 10_900 + 2_357, 205 + 369 + 95), ("codex", 49_742, 220)],
)
def test_a_native_prompt_on_the_wire_counts_claude_codes_cache(
    tmp_path: Path, name: str, prompt: int, output: int
) -> None:
    """Claude Code names its input without the cache and its cache reads and writes apart;
    its prompt is their sum, as orrery stores it. Codex's standard name holds the cache."""
    body = (NATIVE_FIXTURES / f"{name}.json").read_bytes()
    record = request_record(
        "11111111-1111-4111-8111-111111111111",
        1,
        method="POST",
        path="/v1/traces",
        body=body,
        sent_at_us=1_000,
        protocol="otlp-http-json",
        workspace="w",
        scenario="s",
        headers={"content-type": "application/json"},
    )
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text(encode([record]), encoding="utf-8")
    spans = recorder.wire_spans(ledger)
    assert recorder.wire_tokens(spans, recorder.PROMPT_ATTRIBUTES) == prompt
    assert recorder.wire_tokens(spans, recorder.OUTPUT_ATTRIBUTES) == output
    tokens = profile.wire(ledger)["L0"]["tokens"]
    assert (tokens["prompt"], tokens["output"]) == (prompt, output)
