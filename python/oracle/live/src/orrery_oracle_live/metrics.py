"""Serial-lane operation conservation, from architecture 15 / campaign C5."""

import base64
import re

from .drivers import Driver, object_json

SERIES = re.compile(r"^orrery_ingest_operations_total\{([^}]*)\} ([0-9]+)$")
LABEL = re.compile(r'(\w+)="([^"\\]*)"')


def counts(driver: Driver) -> dict[str, int]:
    answer = driver.api("GET", "/metrics")
    if answer.status != 200:
        raise ValueError("metrics unavailable")
    raw = object_json(answer.body).get("raw_b64")
    if not isinstance(raw, str):
        raise ValueError("metrics body is not Prometheus text")
    result = {"accepted": 0, "duplicate": 0, "rejected": 0}
    for line in base64.b64decode(raw).decode().splitlines():
        match = SERIES.fullmatch(line)
        if match:
            labels = dict(LABEL.findall(match[1]))
            outcome = labels["result"]
            result[outcome] = result.get(outcome, 0) + int(match[2])
    return result
