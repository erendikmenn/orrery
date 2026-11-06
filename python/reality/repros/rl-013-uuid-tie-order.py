#!/usr/bin/env python3
"""RL-013: runs that start in the same microsecond sort by ClickHouse's UUID order.

Standalone, standard library only, against any orrery in local auth mode:

    python3 rl-013-uuid-tie-order.py http://127.0.0.1:49484

Exits 1 while the divergence exists. Data-model section 6 orders siblings by
`(start_time, run_id)`, and section 5 notes that ClickHouse compares UUIDs by 64-bit
halves, not in byte order, so its SQL has to use `UUIDToNum`. The runs query does not:
two runs with one start time come back in an order no reader of the ids would predict.
Real traffic gets such ties: an agent's model call and the tool it asked for arrive on
one stream line.
"""

import json
import sys
import time
import urllib.request
from datetime import UTC, datetime
from uuid import uuid4

# The first half of LOW sorts first, the second half of LOW sorts last.
LOW = "01a1b100-3399-765a-b47c-1eb4a98c0768"
HIGH = "01a1b100-3399-7af7-8ac6-48501d23cb88"


def call(endpoint: str, path: str, body: dict, headers: dict[str, str]) -> dict:
    data = json.dumps(body).encode()
    merged = {"content-type": "application/json", **headers}
    request = urllib.request.Request(endpoint + path, data, merged, method="POST")
    with urllib.request.urlopen(request, timeout=30) as answer:
        raw = answer.read()
    return json.loads(raw) if raw else {}


def main(endpoint: str) -> int:
    name = "rl-013-" + uuid4().hex[:8]
    workspace = call(endpoint, "/api/v1/workspaces", {"name": name}, {})["id"]
    scoped = {"x-workspace-id": workspace}
    project = call(endpoint, "/api/v1/projects", {"name": "p"}, scoped)["id"]
    moment = datetime.now(UTC)
    for run in (LOW, HIGH):
        body = {
            "id": run,
            "trace_id": run,
            "session_id": project,
            "name": "tie",
            "run_type": "chain",
            "dotted_order": f"{moment:%Y%m%dT%H%M%S%f}Z{run}",
            "start_time": moment.isoformat(),
        }
        call(endpoint, "/langsmith/runs", body, {"x-tenant-id": workspace})
    window = {"from": "2020-01-01T00:00:00Z", "to": "2100-01-01T00:00:00Z"}
    query = {"project_ids": [project], "time_range": window, "limit": 10}
    query["sort"] = {"field": "start_time", "direction": "desc"}
    found: list[str] = []
    for _ in range(100):
        found = [row["id"] for row in call(endpoint, "/api/v1/runs/query", query, scoped)["items"]]
        if len(found) == 2:
            break
        time.sleep(0.1)
    print("newest first, ties by id descending, should be:", [HIGH, LOW])
    print("returned:                                      ", found)
    return 0 if found == [HIGH, LOW] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1].rstrip("/")))
