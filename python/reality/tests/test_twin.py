"""The mock twins are built from the fixtures that own them and reach the wire offline."""

import base64
import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from orrery_oracle.ledger import attempts, decode
from orrery_reality import recorder, twin
from orrery_reality.scenario import SCENARIOS

WORKSPACE = "01a1b01c-869b-7134-8d34-ed178c48d747"
PROJECT = "01a1b01c-869b-7134-8d34-ed178c48d748"
INFO = {
    "version": "0",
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

    do_GET = do_POST = do_PATCH = _answer


@pytest.fixture
def stub() -> Iterator[str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()
    server.server_close()


def sent(item: twin.Twin, scenario: str, stub: str, tmp_path: Path) -> list[dict[str, Any]]:
    ledger = tmp_path / "ledger.jsonl"
    with recorder.recording(stub, ledger, scenario, WORKSPACE) as (url, state):
        target = twin.Target(url, WORKSPACE, "project", PROJECT, ledger)
        item.send(SCENARIOS[scenario], target)
    assert state.undecoded == []
    rows = attempts(decode(ledger.read_text()))
    return [dict(row) for row in rows if row["method"] != "GET"]


def decoded(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The operations of recorded bytes; the ledger itself keeps only their digests."""
    return [
        dict(op.fields)
        for row in rows
        for op in recorder.operations_of(
            row["method"],
            row["path"],
            row["protocol"],
            base64.b64decode(row["body_b64"]),
            row["headers"],
        )
    ]


def test_constants_come_from_the_fixture_files() -> None:
    assert twin.USAGE == {"input_tokens": 7, "output_tokens": 3, "total_tokens": 10}
    assert json.loads(twin.MESSAGES)[0]["parts"][0]["content"] == "Say ok"
    assert twin.ORDERS[42] == ("shipped", 7)
    with pytest.raises(KeyError):
        twin.fixture_constant(twin.E2E_OTLP, "no_such_constant")


def test_every_scenario_has_steps_and_an_oracle_plan() -> None:
    assert set(twin.STEPS) == set(SCENARIOS)
    assert {scenario.mock_plan for scenario in SCENARIOS.values()} <= set(twin.ORACLE_PLANS)
    for name, steps in twin.STEPS.items():
        assert {step.tool for step in steps} <= set(SCENARIOS[name].tools)


@pytest.mark.parametrize("scenario", sorted(SCENARIOS))
@pytest.mark.parametrize("item", twin.TWINS, ids=lambda item: item.name)
def test_a_twin_reaches_the_wire_and_decodes(
    item: twin.Twin, scenario: str, stub: str, tmp_path: Path
) -> None:
    rows = sent(item, scenario, stub, tmp_path)
    assert rows
    assert all(row["status"] in (200, 202) for row in rows)
    protocols = {str(row["protocol"]) for row in rows}
    if item.channel == "langsmith":
        assert protocols == {"langsmith-multipart"}
    else:
        assert protocols == {"otlp-http-protobuf"}


def test_the_oracle_twin_of_big_output_sends_what_the_machine_calls_large(
    stub: str, tmp_path: Path
) -> None:
    item = next(item for item in twin.TWINS if item.name == "oracle-multipart")
    rows = sent(item, "big-output", stub, tmp_path)
    fields = decoded(rows)
    texts = [
        field["outputs"]["text"]
        for field in fields
        if isinstance(field.get("outputs"), dict) and "text" in field["outputs"]
    ]
    assert "a" * 65536 in texts
    assert "é" * 35000 in texts
    assert any(field.get("error") == "synthetic-error" for field in fields)


def test_a_failing_step_records_the_fixture_error_on_the_otlp_twin(
    stub: str, tmp_path: Path
) -> None:
    item = next(item for item in twin.TWINS if item.name == "e2e-otlp")
    rows = sent(item, "big-output", stub, tmp_path)
    spans = decoded(rows)
    failed = [span for span in spans if span.get("status", {}).get("code") == "STATUS_CODE_ERROR"]
    assert [span["name"] for span in failed] == ["execute_tool Read"]
    assert failed[0]["events"][0]["name"] == "exception"


@pytest.mark.parametrize("scenario", ["fix-calc", "plain-fact", "wrong-name"])
@pytest.mark.parametrize("item", twin.IMPROVED_TWINS, ids=lambda item: item.name)
def test_an_improved_twin_reaches_the_wire_and_decodes(
    item: twin.Twin, scenario: str, stub: str, tmp_path: Path
) -> None:
    rows = sent(item, scenario, stub, tmp_path)
    assert rows
    assert decoded(rows)


def test_an_improved_twin_has_the_shape_of_a_recorded_run(stub: str, tmp_path: Path) -> None:
    item = next(item for item in twin.IMPROVED_TWINS if item.name == "recorded-langsmith")
    fields = decoded(sent(item, "fix-calc", stub, tmp_path))
    usage = [
        field["outputs"]["usage_metadata"]
        for field in fields
        if isinstance(field.get("outputs"), dict) and "usage_metadata" in field["outputs"]
    ]
    assert len(usage) == 4
    assert all(row["input_tokens"] > 1000 for row in usage)
    assert all("cache_read" in row["input_token_details"] for row in usage)
    assert sum(row["total_cost"] for row in usage) > 0
    starts = {field["start_time"] for field in fields if field.get("start_time")}
    assert len(starts) >= 4


def test_a_failed_step_prints_what_a_real_tool_prints() -> None:
    tools = twin.recorded_tools(SCENARIOS["wrong-name"])
    assert [tool.failed for tool in tools] == [True, False]
    assert "File does not exist" in tools[0].output
    assert tools[1].output.startswith("server:")
