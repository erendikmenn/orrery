"""Single-create ledger conservation; independent of product merge/oracle code."""

from __future__ import annotations

import json
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

from .common import acknowledged as is_acknowledged
from .common import request


def ledger_summary(
    path: Path, fault_start_us: int, fault_end_us: int, *, transport_errors_allowed: bool = False
) -> dict[str, Any]:
    statuses: Counter[str] = Counter()
    during: Counter[str] = Counter()
    acknowledged: set[str] = set()
    violations = []
    requests = set()
    with path.open() as source:
        for line in source:
            row = json.loads(line)  # A torn ledger is an infrastructure error, never ignored.
            if row["schema_version"] != 1 or row["protocol"] != "single":
                raise ValueError("conservation requires the single-create ledger profile")
            if row["req"] in requests or len(row["ops"]) != 1:
                raise ValueError("duplicate request or ambiguous ledger acknowledgement")
            requests.add(row["req"])
            status = row["status"]
            statuses[str(status)] += 1
            if row["sent_at_us"] <= fault_end_us and row["completed_at_us"] >= fault_start_us:
                during[str(status)] += 1
            retry = row["retry_after_s"]
            if (
                status not in (202, 409, 429, 503)
                and not (status is None and transport_errors_allowed)
            ) or (status in (429, 503) and (type(retry) is not int or retry <= 0)):
                violations.append({"req": row["req"], "status": status, "retry_after_s": retry})
            if is_acknowledged(status):
                acknowledged.add(str(uuid.UUID(row["ops"][0]["run"])))
    if not requests:
        raise ValueError("empty load ledger")
    return {
        "requests": len(requests),
        "statuses": dict(statuses),
        "fault_overlap_statuses": dict(during),
        "contract_violations": violations,
        "acknowledged_runs": sorted(acknowledged),
    }


def check_runs(runs: list[str], port: int, deadline_seconds: float) -> dict[str, Any]:
    pending = set(runs)
    errors: dict[str, int | None] = {}
    deadline = time.monotonic() + deadline_seconds
    started = time.monotonic()

    def read(run: str) -> tuple[str, int | None, bool]:
        try:
            status, _, body = request(
                port,
                f"/api/v1/runs/{run}?trace_id={run}",
                authenticated=True,
                timeout=2,
            )
            return run, status, status == 200 and json.loads(body).get("id") == run
        except Exception:
            return run, None, False

    with ThreadPoolExecutor(max_workers=8) as pool:
        while pending and time.monotonic() < deadline:
            batch = sorted(pending)
            for offset in range(0, len(batch), 8):
                if time.monotonic() >= deadline:
                    break
                for run, status, found in pool.map(read, batch[offset : offset + 8]):
                    errors[run] = status
                    if found:
                        pending.remove(run)
            if pending:
                time.sleep(0.2)
    return {
        "acknowledged": len(runs),
        "readable": len(runs) - len(pending),
        "lost_acknowledged_runs": sorted(pending.intersection(errors)),
        "unattempted_runs": sorted(pending.difference(errors)),
        "elapsed_seconds": time.monotonic() - started,
        "unresolved_read_statuses": {
            run: errors.get(run) for run in sorted(pending.intersection(errors))
        },
    }
