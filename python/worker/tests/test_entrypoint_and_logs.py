"""The console script: settings errors, signals, and the log lines it starts."""

from __future__ import annotations

import asyncio
import json
import logging
import os
import signal
import socket
from collections.abc import Iterator
from typing import ClassVar

import pytest

import orrery_worker.__main__ as entry
from orrery_worker import logs, settings
from orrery_worker.logs import JsonFormatter, TextFormatter, configure
from orrery_worker.registry import Registry
from orrery_worker.settings import Settings, SettingsError

TOKEN = "orrw_abcdefghijkl_" + "s" * 43


@pytest.fixture
def restored_logging() -> Iterator[None]:
    root = logging.getLogger("orrery_worker")
    noisy = [logging.getLogger(name) for name in ("httpx", "httpcore")]
    saved = (root.handlers[:], root.level, root.propagate, [n.level for n in noisy])
    yield
    root.handlers[:], root.level, root.propagate = saved[0], saved[1], saved[2]
    for logger, level in zip(noisy, saved[3], strict=True):
        logger.setLevel(level)


class FakeWorker:
    """Stands in for ``Worker``: sends its process a signal, waits for the stop."""

    made: ClassVar[list[FakeWorker]] = []

    def __init__(self, settings: Settings, registry: Registry) -> None:
        self.settings = settings
        self.registry = registry
        self.stopped = False
        FakeWorker.made.append(self)

    async def run(self, stop: asyncio.Event) -> None:
        os.kill(os.getpid(), FakeWorker.send)
        await asyncio.wait_for(stop.wait(), timeout=5)
        self.stopped = True

    send: signal.Signals = signal.SIGTERM


@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT])
def test_a_signal_stops_the_worker(monkeypatch: pytest.MonkeyPatch, signum: signal.Signals) -> None:
    FakeWorker.made = []
    FakeWorker.send = signum
    monkeypatch.setattr(entry, "Worker", FakeWorker)
    the_settings = Settings(url="http://x", token=TOKEN, worker_id="w")
    asyncio.run(entry._run(the_settings))
    [worker] = FakeWorker.made
    assert worker.stopped
    assert worker.settings is the_settings
    assert worker.registry.kinds == ["credential_check", "evaluate_run", "run_experiment_target"]


def test_bad_settings_exit_with_status_2_naming_the_setting(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv("ORRERY_WORKER_TOKEN", raising=False)
    with pytest.raises(SystemExit) as raised:
        entry.main()
    assert raised.value.code == 2
    captured = capsys.readouterr()
    assert captured.out == ""
    assert captured.err.startswith("orrery-worker: ORRERY_WORKER_TOKEN must be a worker token")


def test_main_configures_logging_from_the_settings(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_WORKER_TOKEN", TOKEN)
    monkeypatch.setenv("ORRERY_WORKER_LOG_FORMAT", "json")
    configured: list[str] = []
    monkeypatch.setattr(entry, "configure", configured.append)
    ran: list[Settings] = []

    async def fake_run(the_settings: Settings) -> None:
        ran.append(the_settings)

    monkeypatch.setattr(entry, "_run", fake_run)
    entry.main()
    assert configured == ["json"]
    assert [s.token for s in ran] == [TOKEN]


def test_a_refused_start_is_logged_and_exits_with_status_2(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ORRERY_WORKER_TOKEN", TOKEN)
    monkeypatch.setattr(entry, "configure", lambda _format: None)
    records: list[logging.LogRecord] = []

    class Keep(logging.Handler):
        def emit(self, record: logging.LogRecord) -> None:
            records.append(record)

    keep = Keep()
    logger = logging.getLogger("orrery_worker")
    logger.addHandler(keep)
    previous = logger.level
    logger.setLevel(logging.INFO)

    async def refuse(_settings: Settings) -> None:
        raise ValueError("no handler for the kinds nope")

    monkeypatch.setattr(entry, "_run", refuse)
    try:
        with pytest.raises(SystemExit) as raised:
            entry.main()
    finally:
        logger.removeHandler(keep)
        logger.setLevel(previous)
    assert raised.value.code == 2
    [record] = records
    assert record.levelno == logging.ERROR
    assert record.getMessage() == "the worker cannot start"
    assert record.__dict__["error"] == "no handler for the kinds nope"


def record(**extra: object) -> logging.LogRecord:
    entry_ = logging.LogRecord(
        "orrery_worker.runtime", logging.WARNING, "f", 1, "msg %s", ("x",), None
    )
    entry_.created = 1_800_000_000.5
    for key, value in extra.items():
        setattr(entry_, key, value)
    return entry_


def test_a_text_line_has_the_time_level_logger_message_and_fields() -> None:
    entry_ = record(job_id="j1", attempt=2)
    assert TextFormatter().format(entry_) == (
        "2027-01-15T08:00:00.500+00:00 WARNING orrery_worker.runtime: msg x job_id=j1 attempt=2"
    )


def test_a_text_line_without_fields_ends_with_the_message() -> None:
    assert TextFormatter().format(record()) == (
        "2027-01-15T08:00:00.500+00:00 WARNING orrery_worker.runtime: msg x"
    )


def test_a_json_line_has_exactly_the_known_fields() -> None:
    entry_ = record(
        worker_id="w",
        job_id="j",
        kind="k",
        attempt=1,
        workspace_id="ws",
        status="s",
        retryable=True,
        retry_in_s=1.5,
        error="e",
        jobs="a,b",
        in_flight=2,
        secret="never",
    )
    assert json.loads(JsonFormatter().format(entry_)) == {
        "timestamp": "2027-01-15T08:00:00.500+00:00",
        "level": "WARNING",
        "logger": "orrery_worker.runtime",
        "message": "msg x",
        "worker_id": "w",
        "job_id": "j",
        "kind": "k",
        "attempt": 1,
        "workspace_id": "ws",
        "status": "s",
        "retryable": True,
        "retry_in_s": 1.5,
        "error": "e",
        "jobs": "a,b",
        "in_flight": 2,
    }


def test_a_json_line_stringifies_what_json_cannot_hold() -> None:
    line = json.loads(JsonFormatter().format(record(error=ValueError("bad"))))
    assert line["error"] == "bad"


@pytest.mark.parametrize(
    ("character", "escaped"),
    [
        ("\\", "\\\\"),
        ("\n", "\\n"),
        ("\r", "\\r"),
        ("\t", "\\t"),
        ("\x1b", "\\u001b"),
        ("\x7f", "\\u007f"),
        ("\x9f", "\\u009f"),
        ("\u2028", "\\u2028"),
        ("\u2029", "\\u2029"),
    ],
)
def test_each_unsafe_character_has_its_escape(character: str, escaped: str) -> None:
    assert logs._escaped(f"a{character}b") == f"a{escaped}b"


@pytest.mark.parametrize("character", ["z", "\x20", "\x7e", "\xa0", "é", "‧"])
def test_safe_characters_stay_as_they_are(character: str) -> None:
    assert logs._escaped(character) == character


def test_configure_writes_text_to_stderr_at_info(
    restored_logging: None, capsys: pytest.CaptureFixture[str]
) -> None:
    configure("text")
    logger = logging.getLogger("orrery_worker")
    logger.info("hello", extra={"job_id": "j"})
    logger.debug("hidden")
    err = capsys.readouterr().err.strip().splitlines()
    assert len(err) == 1
    assert err[0].endswith("INFO orrery_worker: hello job_id=j")
    assert logger.propagate is False
    assert logger.level == logging.INFO
    assert len(logger.handlers) == 1


def test_configure_writes_json_when_asked(
    restored_logging: None, capsys: pytest.CaptureFixture[str]
) -> None:
    configure("json", level=logging.DEBUG)
    logger = logging.getLogger("orrery_worker")
    logger.debug("detail")
    line = json.loads(capsys.readouterr().err.strip())
    assert line["level"] == "DEBUG"
    assert line["message"] == "detail"


def test_configure_replaces_the_handlers_and_quiets_http_libraries(restored_logging: None) -> None:
    logger = logging.getLogger("orrery_worker")
    logger.addHandler(logging.NullHandler())
    configure("text")
    configure("text")
    assert len(logger.handlers) == 1
    assert isinstance(logger.handlers[0].formatter, TextFormatter)
    assert logging.getLogger("httpx").level == logging.WARNING
    assert logging.getLogger("httpcore").level == logging.WARNING


def base_env(**extra: str) -> dict[str, str]:
    return {"ORRERY_WORKER_TOKEN": TOKEN, **extra}


def test_every_setting_has_its_documented_default() -> None:
    the_settings = Settings.from_env(base_env(ORRERY_WORKER_ID="w"))
    assert the_settings == Settings(
        url="http://127.0.0.1:8484",
        token=TOKEN,
        worker_id="w",
        concurrency=4,
        kinds=(),
        lease_seconds=60,
        wait_seconds=20,
        shutdown_grace_seconds=10,
        http_timeout_seconds=30,
        llm_timeout_seconds=150,
        log_format="text",
    )


@pytest.mark.parametrize(
    ("name", "field", "low", "high"),
    [
        ("ORRERY_WORKER_CONCURRENCY", "concurrency", 1, 32),
        ("ORRERY_WORKER_LEASE_SECONDS", "lease_seconds", 10, 600),
        ("ORRERY_WORKER_WAIT_SECONDS", "wait_seconds", 0, 20),
        ("ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS", "shutdown_grace_seconds", 0, 300),
        ("ORRERY_WORKER_HTTP_TIMEOUT_SECONDS", "http_timeout_seconds", 1, 300),
        ("ORRERY_WORKER_LLM_TIMEOUT_SECONDS", "llm_timeout_seconds", 1, 900),
    ],
)
def test_numeric_settings_accept_their_bounds_and_refuse_beyond_them(
    name: str, field: str, low: int, high: int
) -> None:
    for value in (low, high):
        assert getattr(Settings.from_env(base_env(**{name: str(value)})), field) == value
    for value in (low - 1, high + 1):
        with pytest.raises(SettingsError) as raised:
            Settings.from_env(base_env(**{name: str(value)}))
        assert str(raised.value) == f"{name} must be between {low} and {high}"


def test_a_blank_number_is_the_default() -> None:
    the_settings = Settings.from_env(base_env(ORRERY_WORKER_CONCURRENCY="  "))
    assert the_settings.concurrency == 4


def test_a_non_number_is_refused_with_its_name() -> None:
    with pytest.raises(SettingsError) as raised:
        settings._int({"ORRERY_N": "12x"}, "ORRERY_N", 1, 0, 100)
    assert str(raised.value) == "ORRERY_N must be a whole number"
    assert raised.value.__cause__ is None


def test_the_int_helper_returns_the_parsed_value() -> None:
    assert settings._int({"N": " 7 "}, "N", 1, 0, 100) == 7
    assert settings._int({}, "N", 5, 0, 100) == 5


def test_urls_lose_surrounding_space_and_trailing_slashes() -> None:
    assert Settings.from_env(base_env(ORRERY_WORKER_URL="  http://o/a/ ")).url == "http://o/a"
    assert Settings.from_env(base_env(ORRERY_WORKER_URL="https://o")).url == "https://o"
    assert Settings.from_env(base_env(ORRERY_WORKER_URL="http://hostX/")).url == "http://hostX"
    assert Settings.from_env(base_env(ORRERY_WORKER_URL="")).url == settings.DEFAULT_URL


@pytest.mark.parametrize("url", ["ftp://x", "HTTP://x", "orrery"])
def test_only_http_and_https_urls_are_accepted(url: str) -> None:
    with pytest.raises(SettingsError) as raised:
        Settings.from_env(base_env(ORRERY_WORKER_URL=url))
    assert str(raised.value) == "ORRERY_WORKER_URL must be an http:// or https:// URL"


def test_a_token_is_read_stripped_and_refused_with_a_hint() -> None:
    assert Settings.from_env({"ORRERY_WORKER_TOKEN": f" {TOKEN} "}).token == TOKEN
    with pytest.raises(SettingsError) as raised:
        Settings.from_env({"ORRERY_WORKER_TOKEN": "orr_x"})
    assert str(raised.value) == (
        "ORRERY_WORKER_TOKEN must be a worker token (orrw_...; `orrery admin create-worker-token`)"
    )


def test_worker_ids_are_validated() -> None:
    assert Settings.from_env(base_env(ORRERY_WORKER_ID=" a.b:c@d/e-f_1 ")).worker_id == (
        "a.b:c@d/e-f_1"
    )
    assert Settings.from_env(base_env(ORRERY_WORKER_ID="x" * 128)).worker_id == "x" * 128
    for bad in ("x" * 129, "a b", "a$b"):
        with pytest.raises(SettingsError) as raised:
            Settings.from_env(base_env(ORRERY_WORKER_ID=bad))
        assert str(raised.value) == (
            "ORRERY_WORKER_ID must be 1 to 128 letters, digits and ._:@/- characters"
        )


def test_kinds_are_split_and_trimmed() -> None:
    the_settings = Settings.from_env(base_env(ORRERY_WORKER_KINDS=" a , ,b,"))
    assert the_settings.kinds == ("a", "b")


def test_the_log_format_is_trimmed_and_checked() -> None:
    assert Settings.from_env(base_env(ORRERY_WORKER_LOG_FORMAT=" json ")).log_format == "json"
    assert Settings.from_env(base_env(ORRERY_WORKER_LOG_FORMAT="")).log_format == "text"
    with pytest.raises(SettingsError) as raised:
        Settings.from_env(base_env(ORRERY_WORKER_LOG_FORMAT="xml"))
    assert str(raised.value) == "ORRERY_WORKER_LOG_FORMAT must be text or json"


def test_the_default_environment_is_the_process_environment(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("ORRERY_WORKER_TOKEN", TOKEN)
    monkeypatch.setenv("ORRERY_WORKER_ID", "from-environ")
    assert Settings.from_env().worker_id == "from-environ"


def test_the_urls_are_derived_from_the_base() -> None:
    the_settings = Settings(url="http://o", token=TOKEN, worker_id="w")
    assert the_settings.api == "http://o/api/v1"
    assert the_settings.llm_base_url == "http://o/api/v1/worker/llm"
    assert TOKEN not in repr(the_settings)


@pytest.mark.parametrize(
    ("hostname", "prefix"),
    [
        ("pod.local", "pod.local"),
        ("h o+st", "h-o-st"),
        ("a" * 200, "a" * 96),
        ("", "worker"),
    ],
)
def test_the_default_worker_id_is_a_sanitized_host_and_the_pid(
    monkeypatch: pytest.MonkeyPatch, hostname: str, prefix: str
) -> None:
    monkeypatch.setattr(socket, "gethostname", lambda: hostname)
    assert settings._default_worker_id() == f"{prefix}-{os.getpid()}"


def test_the_default_worker_id_is_used_when_none_is_set(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(socket, "gethostname", lambda: "box")
    assert Settings.from_env(base_env()).worker_id == f"box-{os.getpid()}"
