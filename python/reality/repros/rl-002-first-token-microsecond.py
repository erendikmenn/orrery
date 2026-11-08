#!/usr/bin/env python3
"""RL-002: first_token_time from a seconds attribute can land one microsecond early.

Standalone, standard library only, against any orrery in local auth mode:

    python3 rl-002-first-token-microsecond.py http://127.0.0.1:25484

Exits 1 while the divergence exists. 1.001 s, written as a double, is slightly
below 1001000 microseconds. Truncating instead of rounding loses a microsecond
that the producer did state.
"""

import json
import sys
import time
import urllib.request
from datetime import UTC, datetime
from uuid import uuid4

SECONDS = 1.001


def call(endpoint: str, method: str, path: str, body: bytes | None, headers: dict[str, str]) -> str:
    request = urllib.request.Request(endpoint + path, body, headers, method=method)
    with urllib.request.urlopen(request, timeout=30) as answer:
        return answer.read().decode()


def main(endpoint: str) -> int:
    plain = {"content-type": "application/json"}
    name = json.dumps({"name": "rl-002-" + uuid4().hex[:8]}).encode()
    workspace = json.loads(call(endpoint, "POST", "/api/v1/workspaces", name, plain))["id"]
    scoped = {**plain, "x-workspace-id": workspace}
    project = json.loads(
        call(endpoint, "POST", "/api/v1/projects", json.dumps({"name": "p"}).encode(), scoped)
    )["id"]
    trace, span = uuid4().hex, uuid4().hex[:16]
    start_us = time.time_ns() // 1000
    attributes = [
        {"key": "langsmith.trace.session_id", "value": {"stringValue": project}},
        {"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
        {"key": "gen_ai.response.time_to_first_chunk", "value": {"doubleValue": SECONDS}},
    ]
    body = {
        "resourceSpans": [
            {
                "scopeSpans": [
                    {
                        "spans": [
                            {
                                "traceId": trace,
                                "spanId": span,
                                "name": "chat",
                                "startTimeUnixNano": str(start_us * 1000),
                                "endTimeUnixNano": str((start_us + 2_000_000) * 1000),
                                "attributes": attributes,
                            }
                        ]
                    }
                ]
            }
        ]
    }
    call(endpoint, "POST", "/v1/traces", json.dumps(body).encode(), scoped)
    run = f"{span}{trace[16:]}"
    run_id = f"{run[:8]}-{run[8:12]}-{run[12:16]}-{run[16:20]}-{run[20:]}"
    stored = json.loads(call(endpoint, "GET", f"/api/v1/runs/{run_id}", None, scoped))
    moment = datetime.fromisoformat(stored["first_token_time"].replace("Z", "+00:00"))
    epoch = datetime(1970, 1, 1, tzinfo=UTC)
    delta = (moment - epoch).total_seconds() * 1_000_000 - start_us
    print(f"stated {round(SECONDS * 1_000_000)} microseconds, stored {round(delta)}")
    return 0 if round(delta) == round(SECONDS * 1_000_000) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1].rstrip("/")))
