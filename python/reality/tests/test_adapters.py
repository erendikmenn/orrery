"""Both SDKs run for real here; only orrery is replaced by a stub behind the recorder."""

import json
import threading
from collections.abc import Iterator
from dataclasses import replace
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from orrery_oracle.ledger import attempts, decode
from orrery_reality import adapters, claude, recorder
from orrery_reality.fixtures import finished
from orrery_reality.recorder import wire_spans, wire_tokens
from orrery_reality.transcript import RunRecord, from_json, to_json

SAMPLE = "claude-haiku-stream.jsonl"
WORKSPACE = "00000000-0000-7000-8000-000000000001"
PROJECT = "00000000-0000-7000-8000-000000000002"
INFO = {
    "version": "0.15.0",
    "batch_ingest_config": {
        "scale_down_nempty_trigger": 4,
        "scale_up_nthreads_limit": 16,
        "scale_up_qsize_trigger": 1000,
        "size_limit": 100,
        "size_limit_bytes": 20971520,
        "use_multipart_endpoint": True,
    },
    "instance_flags": {"zstd_compression_enabled": True},
}


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _answer(self) -> None:
        self.rfile.read(int(self.headers.get("content-length") or 0))
        answer = json.dumps(INFO if self.path.endswith("/info") else {}).encode()
        self.send_response(200 if self.command == "GET" or "traces" in self.path else 202)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(answer)))
        self.end_headers()
        self.wfile.write(answer)

    do_GET = do_POST = _answer


@pytest.fixture
def stub() -> Iterator[str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()
    server.server_close()


def run() -> RunRecord:
    return claude.parse(finished(SAMPLE), "the prompt", "2.1.291")


def test_every_tool_result_reaches_exactly_one_call_after_the_one_that_asked() -> None:
    planned = adapters.plan(run())
    assert planned[0].messages == [{"role": "user", "content": "the prompt"}]
    delivered = [m["tool_call_id"] for item in planned[1:] for m in item.messages]
    assert sorted(delivered) == sorted(tool.call_id for tool in run().tool_calls)
    assert [m["role"] for m in planned[1].messages] == ["tool"]


def test_tools_without_a_link_go_to_the_next_call_to_end() -> None:
    record = run()
    calls = tuple(replace(call, tool_call_ids=()) for call in record.model_calls)
    tool = record.tool_calls[0]
    moved = replace(tool, end_us=calls[0].end_us + 1)
    planned = adapters.plan(replace(record, model_calls=calls, tool_calls=(moved,)))
    assert [m.get("tool_call_id") for m in planned[1].messages] == [tool.call_id]


def test_the_whole_session_cost_rides_on_the_last_call() -> None:
    planned = adapters.plan(run())
    assert [item.cost == 0 for item in planned[:-1]] == [True, True]
    assert sum(item.cost or 0 for item in planned) == run().cost_usd


def test_no_reported_cost_stays_unreported() -> None:
    planned = adapters.plan(replace(run(), cost_usd=None))
    assert all(item.cost is None for item in planned)


def test_records_survive_a_round_trip_through_json() -> None:
    record = run()
    assert from_json(json.loads(json.dumps(to_json(record)))) == record
    assert from_json(to_json(replace(record, cost_usd=None))).cost_usd is None


def operations(ledger: Path) -> list[Any]:
    rows = attempts(decode(ledger.read_text()))
    return [op for row in rows for op in row["ops"]]  # type: ignore[union-attr]


def test_langsmith_sdk_bytes_decode_into_a_post_and_patch_per_run(
    stub: str, tmp_path: Path
) -> None:
    ledger = tmp_path / "ledger.jsonl"
    record = run()
    with recorder.recording(stub, ledger, "s", WORKSPACE) as (address, state):
        emitted = adapters.emit_langsmith(record, address, "project", WORKSPACE)
    expected = 1 + len(record.model_calls) + len(record.tool_calls)
    assert state.undecoded == []
    kinds = [op["kind"] for op in operations(ledger)]
    assert kinds.count("post") == expected
    # RL-011: an operation queued before /info has answered goes out with its patch merged in.
    assert kinds.count("patch") in (0, expected)
    assert len(emitted.calls) == len(record.model_calls)
    assert len(emitted.tools) == len(record.tool_calls)
    multipart = [
        row
        for row in attempts(decode(ledger.read_text()))
        if row.get("protocol") == "langsmith-multipart"
    ]
    assert multipart
    assert multipart[0]["headers"]["x-tenant-id"] == WORKSPACE  # type: ignore[index, call-overload]


def test_otel_sdk_bytes_carry_the_reported_tokens_and_text(stub: str, tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    record = run()
    with recorder.recording(stub, ledger, "s", WORKSPACE) as (address, state):
        emitted = adapters.emit_otel(record, address, "project", PROJECT, WORKSPACE)
    assert state.undecoded == []
    spans = wire_spans(ledger)
    assert len(spans) == 1 + len(record.model_calls) + len(record.tool_calls)
    assert wire_tokens(spans, ("gen_ai.usage.input_tokens",)) == record.usage.prompt_total
    assert wire_tokens(spans, ("gen_ai.usage.output_tokens",)) == record.usage.output
    cached = wire_tokens(spans, ("gen_ai.usage.cache_read.input_tokens",))
    assert cached == record.usage.cache_read
    names = {span["name"] for span in spans}
    assert f"chat {record.model}" in names
    assert "execute_tool Read" in names
    assert emitted.trace_id.replace("-", "") == spans[0]["traceId"]
    assert len({span["traceId"] for span in spans}) == 1


def test_otel_marks_a_failed_tool_and_a_failed_run(stub: str, tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    record = run()
    broken = replace(record.tool_calls[0], is_error=True, output="boom")
    failed = replace(record, tool_calls=(broken,), error="run failed", cost_usd=Decimal("0.5"))
    with recorder.recording(stub, ledger, "s", WORKSPACE) as (address, _):
        adapters.emit_otel(failed, address, "project", PROJECT, WORKSPACE)
    statuses = {span["name"]: span.get("status", {}) for span in wire_spans(ledger)}
    assert statuses["execute_tool Read"]["message"] == "boom"
    assert statuses["invoke_agent claude-code"]["message"] == "run failed"
