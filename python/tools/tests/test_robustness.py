"""Conservation and isolation guards must reject false green campaign results."""

from __future__ import annotations

import json
import subprocess
import sys
import uuid
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from soak import conservation, probes
from soak.catalog import Fault
from soak.common import (
    SLOW_STEP_SECONDS,
    Stack,
    StepError,
    failure_reason,
    failure_record,
    step_name,
)
from soak.run import record_cleanup_failure, wait_ports_released


def record(status: int | None, retry: int | None = None) -> dict[str, Any]:
    return {
        "schema_version": 1,
        "req": str(uuid.uuid4()),
        "protocol": "single",
        "ops": [{"run": str(uuid.uuid4())}],
        "status": status,
        "retry_after_s": retry,
        "sent_at_us": 100,
        "completed_at_us": 300,
    }


def test_acknowledged_and_rejected_operations_are_distinct(tmp_path: Path) -> None:
    rows = [record(202), record(429, 1), record(503, 2), record(500), record(None), record(503)]
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text("".join(json.dumps(row) + "\n" for row in rows))
    summary = conservation.ledger_summary(ledger, 150, 250)
    assert summary["acknowledged_runs"] == [rows[0]["ops"][0]["run"]]
    assert len(summary["contract_violations"]) == 3
    assert summary["statuses"] == summary["fault_overlap_statuses"]


@pytest.mark.parametrize("fault", ["duplicate", "torn", "batch", "empty"])
def test_ambiguous_or_incomplete_ledger_cannot_pass(tmp_path: Path, fault: str) -> None:
    row = record(202)
    if fault == "batch":
        row["protocol"] = "batch"
    text = json.dumps(row) + "\n"
    text = {"duplicate": text * 2, "torn": text + "{", "empty": ""}.get(fault, text)
    ledger = tmp_path / "ledger.jsonl"
    ledger.write_text(text)
    with pytest.raises(ValueError, match=r"duplicate|Expecting|single-create|empty"):
        conservation.ledger_summary(ledger, 150, 250)


def test_readback_requires_matching_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    present, wrong, absent = (str(uuid.uuid4()) for _ in range(3))

    def read(_port: int, path: str, **_kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        run = path.split("/")[-1].split("?")[0]
        if run == present:
            return 200, {}, json.dumps({"id": present}).encode()
        if run == wrong:
            return 200, {}, b'{"id":"incorrect"}'
        return 404, {}, b"{}"

    monkeypatch.setattr(conservation, "request", read)
    result = conservation.check_runs([present, wrong, absent], 30001, 0.05)
    assert result["readable"] == 1
    assert set(result["lost_acknowledged_runs"]) == {wrong, absent}
    assert result["unattempted_runs"] == []
    # Expiring before any read is incomplete measurement, not observed loss.
    result = conservation.check_runs([present], 30001, 0)
    assert result["lost_acknowledged_runs"] == []
    assert result["unattempted_runs"] == [present]
    assert result["readable"] == 0


def test_canary_uses_the_contract_route_and_checks_known_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    known: dict[str, Any] = {}

    def request(_port: int, path: str, **kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        if kwargs.get("method") == "POST":
            assert path == "/langsmith/runs"
            known.update(json.loads(kwargs["body"]))
            return 202, {}, b"{}"
        assert path.startswith("/api/v1/runs/")
        return (
            200,
            {},
            json.dumps(
                {
                    "id": known["id"],
                    "name": known["name"],
                    "outputs": {"value": known["outputs"]},
                }
            ).encode(),
        )

    monkeypatch.setattr(probes, "request", request)
    result = probes.canary({"ORRERY_INGEST_PORT": 30001, "ORRERY_HTTP_PORT": 30002}, "test", 3)
    assert result["contract_ok"]
    assert result["readback_ok"]


@pytest.mark.parametrize("project", ["orrery", "orrery-campaign", "other-123"])
def test_shared_or_unvalidated_project_is_refused(project: str) -> None:
    with pytest.raises(ValueError, match="unsafe compose project"):
        Stack({"COMPOSE_PROJECT_NAME": project})


def test_fault_targets_are_selected_by_exact_project_and_service_labels(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    commands = []

    def command(args: list[str], *, timeout: float = 120) -> str:
        commands.append(args)
        return "abcdef123456\n"

    monkeypatch.setattr(stack, "command", command)
    stack.fault("clickhouse-proxy", {"mode": "cut"})
    assert "label=com.docker.compose.project=orrery-campaign-test-123" in commands[0]
    assert "label=com.docker.compose.service=clickhouse-proxy" in commands[0]
    assert commands[1][:3] == ["docker", "exec", "abcdef123456"]


def test_postgres_probes_use_read_only_transactions(monkeypatch: pytest.MonkeyPatch) -> None:
    stack = Stack(
        {"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123", "ORRERY_TEST_DATABASE": "test"}
    )
    calls = []

    def call(*args: str, timeout: float = 120) -> str:
        calls.append(args)
        return '{"connections":2}'

    monkeypatch.setattr(stack, "call", call)
    assert stack.postgres("SELECT json_build_object('connections',2)") == {"connections": 2}
    assert calls[0][-1].startswith("BEGIN READ ONLY; SET LOCAL statement_timeout=")


def test_subprocess_failure_never_reflects_output(monkeypatch: pytest.MonkeyPatch) -> None:
    import subprocess

    def failed(*args: Any, **kwargs: Any) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess([], 1, "synthetic-private-output", "private-error")

    monkeypatch.setattr(subprocess, "run", failed)
    with pytest.raises(RuntimeError, match="raw output suppressed") as caught:
        Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"}).command(["false"])
    assert "synthetic-private-output" not in str(caught.value)


def test_failed_step_records_name_exit_code_and_marker_without_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess

    private = "SYNTHETIC_PRIVATE_OUTPUT"

    def failed(*args: Any, **kwargs: Any) -> subprocess.CompletedProcess[str]:
        output = f"Error: cannot replay workspace {private}: {private}"
        return subprocess.CompletedProcess([], 3, private, output)

    monkeypatch.setattr(subprocess, "run", failed)
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    with pytest.raises(StepError) as caught:
        stack.call("run", "--rm", "--no-deps", "api", "replay", "--token", private)
    assert failure_record("upgrade-restore", caught.value) == {
        "phase": "upgrade-restore",
        "category": "StepError",
        "step": "docker compose run api replay",
        "exit_code": 3,
        "reason": "cannot replay workspace",
    }
    assert private not in str(caught.value)


def test_timed_out_step_keeps_its_name_and_no_captured_output(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import subprocess

    private = "SYNTHETIC_PRIVATE_OUTPUT"

    def expired(*args: Any, **kwargs: Any) -> None:
        raise subprocess.TimeoutExpired(["docker", private], 5, output=private)

    monkeypatch.setattr(subprocess, "run", expired)
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    with pytest.raises(StepError) as caught:
        stack.call("stop", "ingest", private, timeout=5, step="stop roles")
    record = failure_record("upgrade-restore", caught.value)
    assert (record["step"], record["exit_code"]) == ("stop roles", None)
    assert record["reason"] == "timed out after 5 s"
    assert private not in json.dumps(record) + str(caught.value)


def test_step_names_keep_only_fixed_words() -> None:
    args = ["docker", "exec", "abc123", "psql", "--password", "s3cret", "SELECT 1", "down"]
    assert step_name(args) == "docker exec psql down"
    assert step_name(["/private/path", "s3cret"]) == "unnamed step"


@pytest.mark.parametrize(
    ("exit_code", "reason"),
    [
        (-9, "killed by signal 9"),
        (137, "exit status suggests signal 9"),
        (1, "no known failure marker in the suppressed output"),
    ],
)
def test_unknown_output_is_never_a_reason(exit_code: int, reason: str) -> None:
    assert failure_reason(exit_code, "SYNTHETIC_PRIVATE_OUTPUT") == reason


def test_host_port_conflicts_have_their_own_reasons() -> None:
    publish = "failed to bind host port 127.0.0.1:36878/tcp: address already in use"
    assert failure_reason(1, publish) == "address already in use"
    guard = "campaign guard: ORRERY_HTTP_PORT is unavailable"
    assert failure_reason(1, guard) == "ORRERY_HTTP_PORT is unavailable"


def test_unexpected_error_text_stays_out_of_the_manifest() -> None:
    record = failure_record("build", ValueError("SYNTHETIC_PRIVATE_OUTPUT"))
    assert record == {"phase": "build", "category": "ValueError"}


def test_cleanup_failure_after_a_verdict_is_a_recorded_error() -> None:
    manifest: dict[str, Any] = {"result": "passed", "cleanup": "not-started"}
    record_cleanup_failure(manifest, StepError("docker compose down", 1, "has active endpoints"))
    assert manifest["result"] == "infrastructure_error"
    assert manifest["result_before_cleanup"] == "passed"
    assert manifest["cleanup"] == "failed"
    assert manifest["error"] == manifest["cleanup_error"]
    assert manifest["error"]["phase"] == "cleanup"
    assert manifest["error"]["step"] == "docker compose down"


def test_cleanup_failure_never_replaces_the_primary_error() -> None:
    primary = failure_record("upgrade-restore", StepError("clickhouse drop", 1, "Timeout exceeded"))
    manifest: dict[str, Any] = {"result": "infrastructure_error", "error": primary}
    record_cleanup_failure(manifest, StepError("docker compose down", None, "timed out after 2 s"))
    assert manifest["error"] == primary
    assert "result_before_cleanup" not in manifest
    assert manifest["cleanup_error"]["reason"] == "timed out after 2 s"


def test_canary_read_timeout_does_not_reclassify_successful_write(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def request(_port: int, _path: str, **kwargs: Any) -> tuple[int, dict[str, str], bytes]:
        if kwargs.get("method") == "POST":
            return 202, {}, b"{}"
        raise TimeoutError

    monkeypatch.setattr(probes, "request", request)
    result = probes.canary({"ORRERY_INGEST_PORT": 30001, "ORRERY_HTTP_PORT": 30002}, "test", 4)
    assert result["contract_ok"]
    assert result["readback_ok"] is False
    assert result["error"] == "TimeoutError"


def test_cleanup_requires_no_project_resources(monkeypatch: pytest.MonkeyPatch) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    monkeypatch.setattr(stack, "command", lambda _args: "remaining-id")
    with pytest.raises(RuntimeError, match="still owns"):
        stack.assert_empty()


def test_cleanup_waits_for_ports_with_the_release_check_only(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    calls: list[list[str]] = []

    def command(args: list[str]) -> str:
        calls.append(args)
        if len(calls) == 1:
            raise StepError(step_name(args), 1, "ORRERY_HTTP_PORT is unavailable")
        return ""

    monkeypatch.setattr(stack, "command", command)
    monkeypatch.setattr("soak.run.time.sleep", lambda _seconds: None)
    wait_ports_released(stack)
    assert len(calls) == 2
    assert step_name(calls[0]) == "python3 scripts/lib/campaign_guard.py"
    assert calls[0][-1] == "--released"


def test_cleanup_reports_a_port_that_stays_held(monkeypatch: pytest.MonkeyPatch) -> None:
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})

    def command(args: list[str]) -> str:
        raise StepError(step_name(args), 1, "ORRERY_S3_PORT is unavailable")

    monkeypatch.setattr(stack, "command", command)
    with pytest.raises(StepError, match="ORRERY_S3_PORT is unavailable"):
        wait_ports_released(stack, timeout=0)


def test_container_steps_outlast_a_sync_of_the_docker_disk(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    timeouts: list[float] = []

    def run(args: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        timeouts.append(kwargs["timeout"])
        return subprocess.CompletedProcess(args, 0, "abc123\n", "")

    monkeypatch.setattr("soak.common.subprocess.run", run)
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    stack.call("down", "--volumes")
    stack.call("run", "--rm", "--no-deps", "api", "migrate")
    Fault(stack, {"action": "stop", "service": "s3"}).apply()
    Fault(stack, {"action": "shutdown_store_outage", "service": "s3"}).apply()
    # 10 GiB of dirty pages take over 100 s to reach the disk, and a step can sync twice.
    assert min(timeouts) >= 300


def test_a_slow_step_is_recorded_by_name_only(monkeypatch: pytest.MonkeyPatch) -> None:
    clock = iter((100.0, 100.0 + SLOW_STEP_SECONDS, 200.0, 201.0))
    monkeypatch.setattr("soak.common.time.monotonic", lambda: next(clock))
    monkeypatch.setattr(
        "soak.common.subprocess.run",
        lambda args, **_kwargs: subprocess.CompletedProcess(args, 0, "", ""),
    )
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    stack.call("up", "-d", "SYNTHETIC_PRIVATE_VALUE")
    stack.call("down")
    assert stack.slow_steps == [{"step": "docker compose up", "seconds": SLOW_STEP_SECONDS}]


def test_a_step_that_times_out_is_also_a_slow_step(monkeypatch: pytest.MonkeyPatch) -> None:
    clock = iter((100.0, 100.0 + SLOW_STEP_SECONDS))
    monkeypatch.setattr("soak.common.time.monotonic", lambda: next(clock))

    def run(args: list[str], **_kwargs: Any) -> subprocess.CompletedProcess[str]:
        raise subprocess.TimeoutExpired(args, SLOW_STEP_SECONDS)

    monkeypatch.setattr("soak.common.subprocess.run", run)
    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-test-123"})
    with pytest.raises(StepError):
        stack.call("down")
    assert stack.slow_steps == [{"step": "docker compose down", "seconds": SLOW_STEP_SECONDS}]


def test_diagnostic_evidence_never_contains_arbitrary_log_values() -> None:
    synthetic = "SYNTHETIC_PRIVATE_LOG_VALUE"
    result = probes.diagnostic_markers("Postgres error: SSLRequest " + synthetic)
    assert result["Postgres error:"] == 1
    assert result["SSLRequest"] == 1
    assert synthetic not in json.dumps(result)


def test_third_opinion_reports_a_split_between_model_rust_and_live(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from soak import audit

    run = str(uuid.uuid4())
    model = {"name": "a", "status": "success", "end_time": 5}
    monkeypatch.setattr(audit, "rust_merge", lambda records: {run: {"run_id": run, **model}})
    agreed = audit.third_opinion({run: model}, {run: dict(model)}, [])
    assert agreed["split_count"] == 0
    assert agreed["runs_compared"] == 1

    monkeypatch.setattr(
        audit, "rust_merge", lambda records: {run: {"run_id": run, **model, "end_time": 6}}
    )
    split = audit.third_opinion({run: model}, {run: dict(model)}, [])
    assert split["split_count"] == 1
    assert split["splits"][0] == {
        "run": run,
        "field": "end_time",
        "model": 5,
        "rust": 6,
        "live": 5,
    }

    monkeypatch.setattr(audit, "rust_merge", lambda records: {})
    absent = audit.third_opinion({run: model}, {run: dict(model)}, [])
    assert absent["splits"] == [{"run": run, "reason": "absent from the Rust merge"}]


def test_every_admitted_scenario_names_an_implemented_fault() -> None:
    from soak.catalog import ACTIONS, CATALOG, read_scenario
    from soak.scenarios import SCENARIOS

    admitted = [read_scenario(path.stem) for path in sorted(CATALOG.glob("*.toml"))]
    for spec in admitted:
        action = spec["fault"]["action"]
        assert action in ACTIONS
        if not spec["blocked_reason"]:
            assert action != "blocked", spec["id"]
            assert 0 < spec["recovery_deadline_s"] <= 300
            assert spec["schedule"]["fault_s"] <= 300
        overlay = SCENARIOS[action].overlay if action in SCENARIOS else None
        if overlay:
            assert (Path(__file__).resolve().parents[3] / overlay).is_file(), overlay


def test_a_status_line_is_read_and_anything_else_is_none() -> None:
    import socket

    from soak.scenarios import read_status

    for payload, expected in (
        (b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n", 400),
        (b"garbage\r\n", None),
        (b"", None),
    ):
        left, right = socket.socketpair()
        with left, right:
            right.sendall(payload)
            right.shutdown(socket.SHUT_WR)
            assert read_status(left, 2) == expected


def test_the_otlp_request_is_a_length_delimited_span() -> None:
    from soak.scenarios import otlp_request, protobuf_field

    assert protobuf_field(1, 300) == b"\x08\xac\x02"
    assert protobuf_field(2, b"ab") == b"\x12\x02ab"
    message = otlp_request("n", 1000)
    # resource_spans (field 1) wrapping scope_spans and the padded span name.
    assert message[0] == 0x0A
    assert 1000 < len(message) < 1200


def test_the_balancer_retries_a_dead_backend_on_the_survivor() -> None:
    import http.server
    import threading

    from soak.common import request
    from soak.scenarios import Balancer, free_lane_port

    class Ok(http.server.BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            self.rfile.read(length)
            self.send_response(202)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, *args: Any) -> None:
            return

    survivor = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Ok)
    threading.Thread(target=survivor.serve_forever, daemon=True).start()
    dead = free_lane_port(set())
    balancer = Balancer(free_lane_port({dead}), [dead, survivor.server_address[1]])
    try:
        status, _, _ = request(balancer.server.server_address[1], "/x", method="POST", body=b"{}")
        assert status == 202
        assert balancer.retries == 1
    finally:
        balancer.close()
        survivor.shutdown()


def test_a_cut_link_holds_bytes_until_it_is_restored() -> None:
    import socket
    import threading

    from soak.scenarios import TcpLink

    server = socket.create_server(("127.0.0.1", 0))
    accepted: list[socket.socket] = []
    threading.Thread(target=lambda: accepted.append(server.accept()[0]), daemon=True).start()
    link = TcpLink(server.getsockname()[1], set())
    try:
        client = socket.create_connection(("127.0.0.1", link.port), timeout=5)
        link.cut.set()
        client.sendall(b"held")
        for _ in range(50):
            if accepted:
                break
            threading.Event().wait(0.05)
        upstream = accepted[0]
        upstream.settimeout(0.5)
        with pytest.raises(TimeoutError):
            upstream.recv(4)
        link.cut.clear()
        upstream.settimeout(5)
        assert upstream.recv(4) == b"held"
        client.close()
        upstream.close()
    finally:
        link.close()
        server.close()


def test_a_single_body_starts_its_dotted_order_with_its_start_time() -> None:
    from datetime import UTC, datetime

    from soak.scenarios import single_body

    start = datetime(2026, 11, 12, 1, 2, 3, 456789, tzinfo=UTC)
    body = json.loads(single_body("r", start, None, 1))
    assert body["dotted_order"] == "20261112T010203456789Zr"
    assert "end_time" not in body
    assert body["outputs"] == {"probe": 1}


def test_a_run_waits_for_a_free_stack_slot(monkeypatch: pytest.MonkeyPatch) -> None:
    from soak import run as runner

    stack = Stack({"COMPOSE_PROJECT_NAME": "orrery-campaign-robustness-7"})
    listings = iter(
        [
            "orrery-trial\norrery-w4\norrery-uiw\nscoliva115\n",
            "orrery-trial\norrery-w4\norrery-campaign-robustness-7\n",
        ]
    )
    monkeypatch.setattr(stack, "command", lambda args, **_: next(listings))
    monkeypatch.setattr("soak.run.time.sleep", lambda seconds: None)
    # Three other orrery projects: wait; two plus this one's own: go.
    assert runner.wait_for_stack_slot(stack) >= 0
    with pytest.raises(StopIteration):
        next(listings)


def test_clickhouse_error_markers_keep_only_the_numeric_code() -> None:
    synthetic = "SYNTHETIC_PRIVATE_LOG_VALUE"
    logs = f"storage error: ClickHouse error 81 (UNKNOWN_DATABASE) {synthetic} ClickHouse error 81 "
    result = probes.diagnostic_markers(logs)
    assert result["storage error:"] == 1
    assert result["ClickHouse error 81"] == 2
    assert synthetic not in json.dumps(result)
    assert "UNKNOWN_DATABASE" not in json.dumps(result)
