#!/usr/bin/env python3
"""RL-001: a JSON number in a run payload comes back as a different number.

Standalone, standard library only, against any orrery in local auth mode:

    python3 rl-001-json-number-digits.py http://127.0.0.1:49484

Exits 1 while the divergence exists. The number is the real total_cost_usd of
a Claude Haiku 5.5 run; a CLI that sums binary doubles reports such values.
"""

import json
import sys
import urllib.request
from datetime import UTC, datetime
from uuid import uuid4

WIRE_NUMBER = "0.018424799999999998"


def call(endpoint: str, method: str, path: str, body: bytes | None, headers: dict[str, str]) -> str:
    request = urllib.request.Request(endpoint + path, body, headers, method=method)
    with urllib.request.urlopen(request, timeout=30) as answer:
        return answer.read().decode()


def main(endpoint: str) -> int:
    plain = {"content-type": "application/json"}
    name = json.dumps({"name": "rl-001-" + uuid4().hex[:8]}).encode()
    workspace = json.loads(call(endpoint, "POST", "/api/v1/workspaces", name, plain))["id"]
    scoped = {**plain, "x-workspace-id": workspace}
    project = json.loads(
        call(endpoint, "POST", "/api/v1/projects", json.dumps({"name": "p"}).encode(), scoped)
    )["id"]
    run = str(uuid4())
    now = datetime.now(UTC)
    body = (
        f'{{"id":"{run}","trace_id":"{run}","session_id":"{project}","name":"x","run_type":"chain",'
        f'"dotted_order":"{now:%Y%m%dT%H%M%S%f}Z{run}","start_time":"{now.isoformat()}",'
        f'"inputs":{{"cost":{WIRE_NUMBER}}}}}'
    ).encode()
    call(endpoint, "POST", "/langsmith/runs", body, {**plain, "x-tenant-id": workspace})
    stored = call(endpoint, "GET", f"/api/v1/runs/{run}", None, scoped)
    value = json.loads(stored, parse_float=str)["inputs"]["value"]["cost"]
    print(f"sent {WIRE_NUMBER}, stored {value}")
    return 0 if value == WIRE_NUMBER else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1].rstrip("/")))
