"""Structured logs on stderr, without payloads or secrets.

Log records carry their context as ``extra`` fields; only the fields of
:data:`FIELDS` are ever written (job ids, kinds, attempts, statuses), so
a payload, a prompt, a completion or a key passed by mistake never reaches
a log line. ``text`` writes ``key=value`` pairs after the message,
``json`` one object per line. Either way one event is one physical line:
``text`` escapes control characters and line separators (CWE-117), since an
error field can quote a remote answer.
"""

from __future__ import annotations

import datetime
import json
import logging
import re
import sys

FIELDS = (
    "worker_id",
    "job_id",
    "kind",
    "attempt",
    "workspace_id",
    "status",
    "retryable",
    "retry_in_s",
    "error",
    "jobs",
    "in_flight",
)


_ESCAPES = {"\\": "\\\\", "\n": "\\n", "\r": "\\r", "\t": "\\t"}
_UNSAFE = re.compile("[\\\\\x00-\x1f\x7f-\x9f\u2028\u2029]")


def _escape_character(match: re.Match[str]) -> str:
    character = match.group()
    return _ESCAPES.get(character) or f"\\u{ord(character):04x}"


def _escaped(text: str) -> str:
    """``text`` as part of one physical line, reversibly."""
    return _UNSAFE.sub(_escape_character, text)


def _fields(record: logging.LogRecord) -> dict[str, object]:
    return {name: getattr(record, name) for name in FIELDS if hasattr(record, name)}


class TextFormatter(logging.Formatter):
    """``time level logger: message key=value ...``."""

    def format(self, record: logging.LogRecord) -> str:
        time = datetime.datetime.fromtimestamp(record.created, datetime.UTC)
        pairs = " ".join(f"{key}={_escaped(str(value))}" for key, value in _fields(record).items())
        line = f"{time.isoformat(timespec='milliseconds')} {record.levelname} {record.name}: "
        return line + _escaped(record.getMessage()) + (f" {pairs}" if pairs else "")


class JsonFormatter(logging.Formatter):
    """One JSON object per line."""

    def format(self, record: logging.LogRecord) -> str:
        time = datetime.datetime.fromtimestamp(record.created, datetime.UTC)
        line = {
            "timestamp": time.isoformat(timespec="milliseconds"),
            "level": record.levelname,
            "logger": record.name,
            "message": record.getMessage(),
            **_fields(record),
        }
        return json.dumps(line, default=str)


def configure(log_format: str, level: int = logging.INFO) -> None:
    """Sends the worker's logs to stderr in ``log_format``; quiets the
    HTTP libraries, whose debug lines name request headers."""
    handler = logging.StreamHandler(sys.stderr)
    handler.setFormatter(JsonFormatter() if log_format == "json" else TextFormatter())
    root = logging.getLogger("orrery_worker")
    root.handlers[:] = [handler]
    root.setLevel(level)
    root.propagate = False
    for noisy in ("httpx", "httpcore"):
        logging.getLogger(noisy).setLevel(logging.WARNING)
