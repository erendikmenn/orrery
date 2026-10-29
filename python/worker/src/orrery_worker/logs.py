"""Structured logs on stderr, without payloads or secrets.

Log records carry their context as ``extra`` fields; only the fields of
:data:`FIELDS` are ever written (job ids, kinds, attempts, statuses), so
a payload, a prompt, a completion or a key passed by mistake never reaches
a log line. ``text`` writes ``key=value`` pairs after the message,
``json`` one object per line.
"""

from __future__ import annotations

import datetime
import json
import logging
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


def _fields(record: logging.LogRecord) -> dict[str, object]:
    return {name: getattr(record, name) for name in FIELDS if hasattr(record, name)}


class TextFormatter(logging.Formatter):
    """``time level logger: message key=value ...``."""

    def format(self, record: logging.LogRecord) -> str:
        time = datetime.datetime.fromtimestamp(record.created, datetime.UTC)
        pairs = " ".join(f"{key}={value}" for key, value in _fields(record).items())
        line = f"{time.isoformat(timespec='milliseconds')} {record.levelname} {record.name}: "
        return line + record.getMessage() + (f" {pairs}" if pairs else "")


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
