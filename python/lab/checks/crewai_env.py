"""Run the unchanged lab crew offline and report what it tried to reach.

Usage: uv run --project python/lab/envs/crewai --locked --group test \
           python python/lab/checks/crewai_env.py

The parent starts this file again as a child with no credentials and the lab's
offline switches. The child's crew talks to a scripted loopback server. An audit
hook denies every non-loopback Python socket resolve, connect and send before it
happens, and an import finder sees every import of what the CrewAI environment
excludes: the `import` audit event misses `importlib.import_module`. Both append
each event to a file as it happens, and the parent reads that file after the
child exits, so work done at interpreter exit counts. Native-code sockets are
not observed.

The child also resolves `egress-probe.invalid` and imports `pdfplumber` once on
purpose. The parent requires exactly one event of each, so a dead detector
cannot pass as a clean run.

This shows that the environment loads and runs. It is not trace evidence and
earns no credit toward an acceptance scenario.
"""

from __future__ import annotations

import importlib
import importlib.metadata
import ipaddress
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
from collections import Counter
from collections.abc import Sequence
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.machinery import ModuleSpec
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
PROBE_HOST = "egress-probe.invalid"
PROBE_MODULE = "pdfplumber"
TRAPPED_MODULES = frozenset({"pdfplumber", "pdfminer", "pypdfium2", "pypdfium2_raw"})
SENTINELS = Counter({("resolve", PROBE_HOST): 1, ("import", PROBE_MODULE): 1})
REQUIRED_KINDS = frozenset({"AGENT", "CHAIN", "LLM", "TOOL"})
EXPECTED_ANSWER = "shipped"
CHILD_TIMEOUT_S = 300
EVENTS_VARIABLE = "ORRERY_CREWAI_ENV_EVENTS"
REPORT_VARIABLE = "ORRERY_CREWAI_ENV_REPORT"

Event = tuple[str, str]


def is_loopback(host: Any) -> bool:
    """Only an exact loopback name or address counts; anything else is egress."""
    if host is None:
        return True
    if isinstance(host, bytes):
        host = host.decode(errors="replace")
    if not isinstance(host, str):
        return False
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def classify(event: str, args: Sequence[Any]) -> Event | None:
    """The egress attempt an audit event describes, if it describes one."""
    if event in ("socket.getaddrinfo", "socket.gethostbyname", "socket.gethostbyaddr"):
        kind, host = "resolve", args[0]
    elif event == "socket.getnameinfo":
        kind, host = "resolve", args[0][0]
    elif event in ("socket.connect", "socket.sendto", "socket.sendmsg"):
        kind = "connect" if event == "socket.connect" else "send"
        # A Unix socket path is a string, and an unaddressed sendmsg passes None.
        if not isinstance(args[1], tuple):
            return None
        host = args[1][0]
    else:
        return None
    return None if is_loopback(host) else (kind, str(host))


def parse_events(log: str) -> Counter[Event]:
    return Counter((kind, detail) for kind, detail in map(json.loads, log.splitlines()))


def verdict(exit_code: int, report: dict[str, Any] | None, events: Counter[Event]) -> list[str]:
    """Why this run fails: a pure reading of what the child left behind."""
    failures = []
    if exit_code != 0:
        failures.append(f"the child exited with {exit_code}")
    if report is None:
        failures.append("the child wrote no report")
    else:
        if EXPECTED_ANSWER not in str(report.get("answer")).lower():
            failures.append(f"the crew answered {report.get('answer')!r}")
        missing_kinds = REQUIRED_KINDS - set(report.get("kinds", ()))
        if missing_kinds:
            failures.append(f"no span of kind {sorted(missing_kinds)}")
        if report.get("probe_resolved") is not False:
            failures.append(f"{PROBE_HOST} resolved: the egress detector did not deny it")
        if report.get("probe_imported") is not False:
            failures.append(f"{PROBE_MODULE} imported: the exclusion failed")
    for (kind, detail), count in sorted((events - SENTINELS).items()):
        failures.append(f"unexpected {kind} of {detail}, {count} time(s)")
    for kind, detail in sorted(SENTINELS - events):
        failures.append(f"the detector is dead: no {kind} event for {detail}")
    return failures


def scripted_reply(body: dict[str, Any], order_id: int, status: str) -> dict[str, Any]:
    """A chat completion that calls the crew's tool once, then gives the status."""
    tools = body.get("tools") or []
    answered = any(message.get("role") == "tool" for message in body.get("messages", []))
    message: dict[str, Any]
    if tools and not answered:
        call = {
            "id": "call_1",
            "type": "function",
            "function": {
                "name": tools[0]["function"]["name"],
                "arguments": json.dumps({"order_id": order_id}),
            },
        }
        message = {"role": "assistant", "content": None, "tool_calls": [call]}
        finish_reason = "tool_calls"
    else:
        message = {"role": "assistant", "content": f"Thought: done\nFinal Answer: {status}"}
        finish_reason = "stop"
    return {
        "id": "scripted",
        "object": "chat.completion",
        "created": 1,
        "model": "scripted",
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    }


def install_detectors(log_path: str) -> None:
    """Record egress and trapped imports as they happen; deny egress before it happens."""
    log = os.open(log_path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)

    def record(kind: str, detail: str) -> None:
        os.write(log, (json.dumps([kind, detail]) + "\n").encode())

    def audit(event: str, args: tuple[Any, ...]) -> None:
        attempt = classify(event, args)
        if attempt is not None:
            record(*attempt)
            raise OSError(f"denied {attempt[0]} of {attempt[1]}")

    class TrappedImports:
        @staticmethod
        def find_spec(name: str, path: Any = None, target: Any = None) -> ModuleSpec | None:
            if name.split(".")[0] in TRAPPED_MODULES:
                record("import", name)
            return None

    sys.addaudithook(audit)
    sys.meta_path.insert(0, TrappedImports)  # type: ignore[arg-type]


def serve_script(order_id: int, status: str, calls: list[int]) -> str:
    """Start the scripted server and return its base URL."""

    class Script(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:
            pass

        def do_POST(self) -> None:
            body = json.loads(self.rfile.read(int(self.headers["content-length"])))
            calls.append(1)
            data = json.dumps(scripted_reply(body, order_id, status)).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Script)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}"


def child() -> int:
    install_detectors(os.environ[EVENTS_VARIABLE])
    try:
        socket.getaddrinfo(PROBE_HOST, 80)
        probe_resolved = True
    except OSError:
        probe_resolved = False
    try:
        importlib.import_module(PROBE_MODULE)
        probe_imported = True
    except ModuleNotFoundError:
        probe_imported = False

    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
    from orrery_lab import applications

    calls: list[int] = []
    url = serve_script(applications.ORDER_ID, applications.STATUS, calls)
    os.environ.update(ORRERY_E2E_ENDPOINT=url, ORRERY_LAB_GATEWAY=url + "/v1")
    memory = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    answer = applications.crewai_app(None, "crewai-env", provider)
    spans = memory.get_finished_spans()
    provider.shutdown()
    report = {
        "crewai": importlib.metadata.version("crewai"),
        "instrumentation": importlib.metadata.version("openinference-instrumentation-crewai"),
        "answer": answer,
        "calls": len(calls),
        "spans": len(spans),
        "kinds": sorted({str((s.attributes or {}).get("openinference.span.kind")) for s in spans}),
        "probe_resolved": probe_resolved,
        "probe_imported": probe_imported,
    }
    Path(os.environ[REPORT_VARIABLE]).write_text(json.dumps(report))
    return 0


def child_environment(work: Path) -> dict[str, str]:
    """A named allowlist: the child inherits no key, whatever the caller's shell holds."""
    lab = str(ROOT / "python/lab")
    if lab not in sys.path:
        sys.path.insert(0, lab)
    from orrery_lab.offline import offline_switches

    home = work / "home"
    home.mkdir(exist_ok=True)
    return {
        **{name: os.environ[name] for name in ("PATH", "LANG") if name in os.environ},
        **offline_switches(work / "crewai-storage"),
        "HOME": str(home),
        "ORRERY_LAB_MODEL": "scripted-model",
        "ORRERY_LAB_CASE": "0",
        "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONPATH": os.pathsep.join((lab, str(ROOT / "python/e2e/src"))),
        EVENTS_VARIABLE: str(work / "events.log"),
        REPORT_VARIABLE: str(work / "report.json"),
    }


def parent() -> int:
    with tempfile.TemporaryDirectory(prefix="crewai-env-", ignore_cleanup_errors=True) as name:
        work = Path(name)
        env = child_environment(work)
        result = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "--child"],
            env=env,
            capture_output=True,
            text=True,
            timeout=CHILD_TIMEOUT_S,
            check=False,
        )
        # The child has exited, so whatever it did at interpreter exit is in the log.
        log = work / "events.log"
        events = parse_events(log.read_text()) if log.exists() else Counter[Event]()
        report_path = work / "report.json"
        report = json.loads(report_path.read_text()) if report_path.exists() else None
    failures = verdict(result.returncode, report, events)
    for failure in failures:
        print(f"crewai-env: {failure}")
    if failures:
        print(result.stdout[-2000:], result.stderr[-2000:], sep="\n", file=sys.stderr)
        return 1
    assert report is not None
    print(
        f"crewai-env: crewai {report['crewai']}, instrumentation {report['instrumentation']}, "
        f"answer {report['answer']!r}, {report['calls']} calls, {report['spans']} spans "
        f"of kinds {report['kinds']}, no egress and no excluded import"
    )
    return 0


if __name__ == "__main__":
    sys.exit(child() if sys.argv[1:] == ["--child"] else parent())
