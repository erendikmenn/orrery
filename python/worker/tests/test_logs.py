import json
import logging

from orrery_worker.logs import JsonFormatter, TextFormatter


def record(**extra: object) -> logging.LogRecord:
    entry = logging.LogRecord(
        "orrery_worker.runtime", logging.INFO, "f", 1, "job started", (), None
    )
    for key, value in extra.items():
        setattr(entry, key, value)
    return entry


def test_only_known_fields_are_written() -> None:
    entry = record(
        job_id="j1",
        kind="credential_check",
        attempt=2,
        job_key="orrj_secret",
        payload={"prompt": "secret"},
    )
    text = TextFormatter().format(entry)
    assert "job started job_id=j1 kind=credential_check attempt=2" in text
    assert "secret" not in text
    line = json.loads(JsonFormatter().format(entry))
    assert line["job_id"] == "j1"
    assert line["level"] == "INFO"
    assert "job_key" not in line
    assert "payload" not in line
