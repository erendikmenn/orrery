"""The offline CrewAI smoke, without CrewAI.

The crew itself needs the CrewAI environment, so only a run of
`python/lab/checks/crewai_env.py` there exercises it. Here the detectors and the
verdict run directly, `parent` runs against a fake child that leaves a chosen
record, and `child` runs against stubs of what it imports.
"""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from collections import Counter
from pathlib import Path
from typing import Any

import pytest

CHECK = Path(__file__).resolve().parents[2] / "lab/checks/crewai_env.py"
SPEC = importlib.util.spec_from_file_location("crewai_env", CHECK)
assert SPEC is not None
assert SPEC.loader is not None
smoke = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = smoke
SPEC.loader.exec_module(smoke)


def report(**changes: Any) -> dict[str, Any]:
    return {
        "answer": "Shipped",
        "kinds": ["AGENT", "CHAIN", "LLM", "None", "TOOL"],
        "probe_resolved": False,
        "probe_imported": False,
        **changes,
    }


def sentinels(**extra: int) -> Counter[tuple[str, str]]:
    events = Counter(smoke.SENTINELS)
    events.update({tuple(key.split(":", 1)): count for key, count in extra.items()})
    return events


def test_a_run_with_only_the_sentinels_passes() -> None:
    assert smoke.verdict(0, report(), sentinels()) == []


def test_a_failed_child_fails() -> None:
    assert smoke.verdict(1, report(), sentinels()) == ["the child exited with 1"]


def test_a_missing_report_fails() -> None:
    assert smoke.verdict(0, None, sentinels()) == ["the child wrote no report"]


def test_a_wrong_answer_fails() -> None:
    assert smoke.verdict(0, report(answer="pending"), sentinels()) == [
        "the crew answered 'pending'"
    ]


@pytest.mark.parametrize("kind", sorted(smoke.REQUIRED_KINDS))
def test_each_required_span_kind_is_required(kind: str) -> None:
    kinds = sorted(smoke.REQUIRED_KINDS - {kind})
    assert smoke.verdict(0, report(kinds=kinds), sentinels()) == [f"no span of kind ['{kind}']"]


@pytest.mark.parametrize("field", ["probe_resolved", "probe_imported"])
@pytest.mark.parametrize("value", [True, None])
def test_a_sentinel_that_did_not_fail_as_planned_fails(field: str, value: bool | None) -> None:
    assert len(smoke.verdict(0, report(**{field: value}), sentinels())) == 1


def test_a_telemetry_resolve_fails_even_after_a_clean_exit() -> None:
    events = sentinels(**{"resolve:telemetry.crewai.com": 8})
    assert smoke.verdict(0, report(), events) == [
        "unexpected resolve of telemetry.crewai.com, 8 time(s)"
    ]


def test_a_second_pdfplumber_import_means_something_else_tried_it() -> None:
    assert smoke.verdict(0, report(), sentinels(**{"import:pdfplumber": 1})) == [
        "unexpected import of pdfplumber, 1 time(s)"
    ]


def test_another_trapped_import_fails() -> None:
    assert smoke.verdict(0, report(), sentinels(**{"import:pypdfium2_raw": 1})) == [
        "unexpected import of pypdfium2_raw, 1 time(s)"
    ]


@pytest.mark.parametrize(
    ("missing", "message"),
    [
        (("resolve", smoke.PROBE_HOST), "no resolve event for egress-probe.invalid"),
        (("import", smoke.PROBE_MODULE), "no import event for pdfplumber"),
    ],
)
def test_a_dead_detector_cannot_pass_as_a_clean_run(missing: tuple[str, str], message: str) -> None:
    events = sentinels()
    del events[missing]
    assert smoke.verdict(0, report(), events) == [f"the detector is dead: {message}"]


@pytest.mark.parametrize(
    ("event", "args", "expected"),
    [
        ("socket.getaddrinfo", ("example.com", 443, 0, 0, 0), ("resolve", "example.com")),
        ("socket.getaddrinfo", (b"example.com", 443, 0, 0, 0), ("resolve", "b'example.com'")),
        ("socket.gethostbyname", ("example.com",), ("resolve", "example.com")),
        ("socket.gethostbyaddr", ("192.0.2.1",), ("resolve", "192.0.2.1")),
        ("socket.getnameinfo", (("192.0.2.1", 80), 0), ("resolve", "192.0.2.1")),
        ("socket.connect", (None, ("192.0.2.1", 443)), ("connect", "192.0.2.1")),
        (
            "socket.connect",
            (None, ("localhost.example.com", 80)),
            ("connect", "localhost.example.com"),
        ),
        ("socket.sendto", (None, ("192.0.2.1", 53)), ("send", "192.0.2.1")),
        ("socket.sendmsg", (None, ("2001:db8::1", 53, 0, 0)), ("send", "2001:db8::1")),
    ],
)
def test_egress_is_recognized(event: str, args: tuple[Any, ...], expected: tuple[str, str]) -> None:
    assert smoke.classify(event, args) == expected


@pytest.mark.parametrize(
    ("event", "args"),
    [
        ("socket.getaddrinfo", ("localhost", 80, 0, 0, 0)),
        ("socket.getaddrinfo", (b"127.0.0.1", 80, 0, 0, 0)),
        ("socket.getaddrinfo", (None, 80, 0, 0, 0)),
        ("socket.gethostbyaddr", ("127.0.0.1",)),
        ("socket.connect", (None, ("127.0.0.1", 80))),
        ("socket.connect", (None, ("127.0.0.2", 80))),
        ("socket.connect", (None, ("::1", 80, 0, 0))),
        ("socket.connect", (None, "/run/app.sock")),
        ("socket.sendto", (None, ("127.0.0.1", 53))),
        ("socket.sendmsg", (None, None)),
        ("socket.bind", (None, ("0.0.0.0", 80))),
        ("open", ("/etc/hosts", "r", 0)),
    ],
)
def test_loopback_and_other_events_are_not_egress(event: str, args: tuple[Any, ...]) -> None:
    assert smoke.classify(event, args) is None


def run_detected(tmp_path: Path, body: str) -> tuple[subprocess.CompletedProcess[str], list[Any]]:
    """Run ``body`` in a real interpreter with the detectors installed."""
    log = tmp_path / "events.log"
    program = (
        "import importlib.util, sys\n"
        f"spec = importlib.util.spec_from_file_location('crewai_env', {str(CHECK)!r})\n"
        "smoke = importlib.util.module_from_spec(spec)\n"
        "sys.modules['crewai_env'] = smoke\n"
        "spec.loader.exec_module(smoke)\n"
        f"smoke.install_detectors({str(log)!r})\n" + body
    )
    result = subprocess.run(
        [sys.executable, "-c", program], capture_output=True, text=True, timeout=60, check=False
    )
    return result, [json.loads(line) for line in log.read_text().splitlines()]


def test_a_resolve_is_recorded_and_denied_before_any_lookup(tmp_path: Path) -> None:
    result, events = run_detected(
        tmp_path,
        "import socket\n"
        "try:\n"
        "    socket.getaddrinfo('egress-probe.invalid', 80)\n"
        "except OSError as error:\n"
        "    print(error)\n",
    )
    assert result.stdout == "denied resolve of egress-probe.invalid\n"
    assert events == [["resolve", "egress-probe.invalid"]]


def test_a_connect_to_a_literal_address_is_recorded_and_denied(tmp_path: Path) -> None:
    result, events = run_detected(
        tmp_path,
        "import socket\n"
        "try:\n"
        "    socket.socket().connect(('192.0.2.1', 80))\n"
        "except OSError as error:\n"
        "    print(error)\n",
    )
    assert result.stdout == "denied connect of 192.0.2.1\n"
    assert events == [["connect", "192.0.2.1"]]


def test_work_at_interpreter_exit_is_on_record(tmp_path: Path) -> None:
    result, events = run_detected(
        tmp_path,
        "import atexit, socket\n"
        "def leave():\n"
        "    try:\n"
        "        socket.getaddrinfo('telemetry.crewai.com', 443)\n"
        "    except OSError:\n"
        "        pass\n"
        "atexit.register(leave)\n",
    )
    assert result.returncode == 0
    assert events == [["resolve", "telemetry.crewai.com"]]


@pytest.mark.parametrize(
    "statement",
    [
        "import pdfminer.six",
        "import importlib; importlib.import_module('pypdfium2_raw')",
        "__import__('pdfplumber')",
    ],
)
def test_each_way_of_importing_a_trapped_module_is_on_record(
    tmp_path: Path, statement: str
) -> None:
    result, events = run_detected(
        tmp_path, f"try:\n    {statement}\nexcept ImportError:\n    print('absent')\n"
    )
    assert result.stdout == "absent\n"
    assert len(events) == 1
    assert events[0][0] == "import"


def test_pillow_is_not_a_trapped_import() -> None:
    # openpyxl and pygments try it legitimately; the family scan covers PIL instead.
    assert "PIL" not in smoke.TRAPPED_MODULES


def test_the_script_calls_the_tool_once_then_answers() -> None:
    tools = [{"function": {"name": "lookup_order"}}]
    first = smoke.scripted_reply({"tools": tools, "messages": []}, 42, "shipped")
    call = first["choices"][0]["message"]["tool_calls"][0]["function"]
    assert call == {"name": "lookup_order", "arguments": '{"order_id": 42}'}
    assert first["choices"][0]["finish_reason"] == "tool_calls"
    after = {"tools": tools, "messages": [{"role": "tool", "content": "fact"}]}
    second = smoke.scripted_reply(after, 42, "shipped")
    assert second["choices"][0]["message"]["content"].endswith("Final Answer: shipped")
    assert smoke.scripted_reply({"messages": []}, 42, "shipped")["choices"][0]["finish_reason"] == (
        "stop"
    )


@pytest.fixture
def isolated_path(monkeypatch: pytest.MonkeyPatch) -> None:
    """child_environment puts python/lab on sys.path; keep it from later tests."""
    monkeypatch.setattr(sys, "path", list(sys.path))


@pytest.mark.usefixtures("isolated_path")
def test_the_child_inherits_no_credential(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY", "LANGSMITH_API_KEY"):
        monkeypatch.setenv(name, "fake-local-test-only")
    env = smoke.child_environment(tmp_path)
    assert not [name for name in env if "KEY" in name or "TOKEN" in name]
    assert env["HOME"] == str(tmp_path / "home")


@pytest.mark.usefixtures("isolated_path")
def test_the_child_uses_the_lab_switches(tmp_path: Path) -> None:
    env = smoke.child_environment(tmp_path)
    assert env["CREWAI_DISABLE_TELEMETRY"] == "true"
    assert env["CREWAI_DISABLE_VERSION_CHECK"] == "true"
    assert env["CREWAI_TRACING_ENABLED"] == "false"
    assert env["CREWAI_STORAGE_DIR"] == str(tmp_path / "crewai-storage")
    assert env["HF_HUB_OFFLINE"] == "1"


CLEAN_EVENTS = [["resolve", smoke.PROBE_HOST], ["import", smoke.PROBE_MODULE]]
SUCCESS = "no egress and no excluded import"


def clean_report() -> dict[str, Any]:
    return report(crewai="1.0", instrumentation="2.0", calls=3, spans=7)


def fake_child(
    path: Path,
    monkeypatch: pytest.MonkeyPatch,
    events: list[list[str]],
    written: dict[str, Any] | None,
    exit_code: int = 0,
) -> None:
    """Make `parent` start a child that leaves this record and exits with this code."""
    script = path / "fake_child.py"
    script.write_text(
        "import json, os, pathlib, sys\n"
        f"with open(os.environ[{smoke.EVENTS_VARIABLE!r}], 'a') as log:\n"
        f"    for event in {events!r}:\n"
        "        log.write(json.dumps(event) + '\\n')\n"
        f"written = {written!r}\n"
        "if written is not None:\n"
        f"    pathlib.Path(os.environ[{smoke.REPORT_VARIABLE!r}]).write_text(json.dumps(written))\n"
        "print('the child speaks', file=sys.stderr)\n"
        f"sys.exit({exit_code})\n"
    )
    monkeypatch.setattr(smoke, "__file__", str(script))


@pytest.mark.usefixtures("isolated_path")
def test_the_parent_passes_a_clean_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_child(tmp_path, monkeypatch, CLEAN_EVENTS, clean_report())
    assert smoke.parent() == 0
    out = capsys.readouterr().out
    assert out.startswith("crewai-env: crewai 1.0, instrumentation 2.0, answer 'Shipped', ")
    assert SUCCESS in out


@pytest.mark.usefixtures("isolated_path")
@pytest.mark.parametrize(
    ("events", "written", "exit_code", "failure"),
    [
        (
            [*CLEAN_EVENTS, *[["resolve", "telemetry.crewai.com"]] * 8],
            clean_report(),
            0,
            "unexpected resolve of telemetry.crewai.com, 8 time(s)",
        ),
        (CLEAN_EVENTS, clean_report(), 3, "the child exited with 3"),
        (CLEAN_EVENTS, None, 0, "the child wrote no report"),
        ([], clean_report(), 0, "the detector is dead: no resolve event"),
    ],
)
def test_the_parent_fails_on_what_the_child_left(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    events: list[list[str]],
    written: dict[str, Any] | None,
    exit_code: int,
    failure: str,
) -> None:
    fake_child(tmp_path, monkeypatch, events, written, exit_code)
    assert smoke.parent() == 1
    captured = capsys.readouterr()
    assert f"crewai-env: {failure}" in captured.out
    assert SUCCESS not in captured.out
    assert "the child speaks" in captured.err


CHILD_STUBS = {
    "opentelemetry/__init__.py": "",
    "opentelemetry/sdk/__init__.py": "",
    "opentelemetry/sdk/trace/__init__.py": (
        "class TracerProvider:\n"
        "    def add_span_processor(self, processor):\n"
        "        pass\n"
        "    def shutdown(self):\n"
        "        pass\n"
    ),
    "opentelemetry/sdk/trace/export/__init__.py": (
        "class SimpleSpanProcessor:\n    def __init__(self, exporter):\n        pass\n"
    ),
    "opentelemetry/sdk/trace/export/in_memory_span_exporter.py": (
        "class Span:\n"
        "    attributes = {'openinference.span.kind': 'AGENT'}\n"
        "class InMemorySpanExporter:\n"
        "    def get_finished_spans(self):\n"
        "        return [Span()]\n"
    ),
    "orrery_lab/__init__.py": "",
    "orrery_lab/applications.py": (
        "ORDER_ID = 42\n"
        "STATUS = 'shipped'\n"
        "def crewai_app(client, project, provider):\n"
        "    return 'Shipped'\n"
    ),
    "crewai-1.0.dist-info/METADATA": "Metadata-Version: 2.1\nName: crewai\nVersion: 1.0\n",
    "openinference_instrumentation_crewai-2.0.dist-info/METADATA": (
        "Metadata-Version: 2.1\nName: openinference-instrumentation-crewai\nVersion: 2.0\n"
    ),
}


def run_child(tmp_path: Path, extra: dict[str, str]) -> tuple[dict[str, Any], Counter[Any]]:
    """Run the real `--child` over stubs of its imports, plus ``extra`` files."""
    stubs = tmp_path / "stubs"
    for relative, source in {**CHILD_STUBS, **extra}.items():
        path = stubs / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
    events = tmp_path / "events.log"
    written = tmp_path / "report.json"
    result = subprocess.run(
        [sys.executable, str(CHECK), "--child"],
        env={
            "PATH": "/usr/bin:/bin",
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONPATH": str(stubs),
            smoke.EVENTS_VARIABLE: str(events),
            smoke.REPORT_VARIABLE: str(written),
        },
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return json.loads(written.read_text()), smoke.parse_events(events.read_text())


def test_the_child_reports_its_probes_failing_as_planned(tmp_path: Path) -> None:
    written, events = run_child(tmp_path, {})
    assert written == {
        "crewai": "1.0",
        "instrumentation": "2.0",
        "answer": "Shipped",
        "calls": 0,
        "spans": 1,
        "kinds": ["AGENT"],
        "probe_resolved": False,
        "probe_imported": False,
    }
    assert events == smoke.SENTINELS


def test_the_child_reports_a_probe_host_that_resolves(tmp_path: Path) -> None:
    # A resolve that reaches no audit hook: the case the flag is there to catch.
    written, events = run_child(
        tmp_path, {"sitecustomize.py": "import socket\nsocket.getaddrinfo = lambda *_: []\n"}
    )
    assert written["probe_resolved"] is True
    assert smoke.verdict(0, written | {"kinds": sorted(smoke.REQUIRED_KINDS)}, events) == [
        "egress-probe.invalid resolved: the egress detector did not deny it",
        "the detector is dead: no resolve event for egress-probe.invalid",
    ]


def test_the_child_reports_a_probe_module_that_imports(tmp_path: Path) -> None:
    written, events = run_child(tmp_path, {"pdfplumber.py": ""})
    assert written["probe_imported"] is True
    assert smoke.verdict(0, written | {"kinds": sorted(smoke.REQUIRED_KINDS)}, events) == [
        "pdfplumber imported: the exclusion failed"
    ]
