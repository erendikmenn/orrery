"""Everything orrery's public read API says about one project, in a comparable form.

Two snapshots of the same bytes must be equal, whichever stack they were read from.
Only values a store assigns at receive time are left out: `VOLATILE` names them,
and nothing a producer sent is ever in that list.
"""

import hashlib
import json
from concurrent.futures import ThreadPoolExecutor
from typing import Any
from uuid import UUID

from orrery_oracle_live.normalize import iso

from .orrery_api import Orrery

VOLATILE = frozenset(
    {
        "last_received_at",
        "first_received_at",
        "received_at",
        "last_seen_at",
        "created_at",
        "updated_at",
        "modified_at",
        "request_id",
        "seq",
    }
)
OFFLOADABLE = ("inputs", "outputs", "error", "events", "extra", "serialized")
MARGIN_US = 1_000_000
READERS = 12


def canonical(value: Any, workspace: str) -> Any:
    """Without receive-time values, and with the workspace named by role, not by id."""
    if isinstance(value, dict):
        return {
            key: canonical(item, workspace)
            for key, item in sorted(value.items())
            if key not in VOLATILE
        }
    if isinstance(value, list):
        return [canonical(item, workspace) for item in value]
    if isinstance(value, str):
        return value.replace(workspace, "<workspace>")
    return value


def digest(value: Any) -> str:
    text = json.dumps(value, sort_keys=True, ensure_ascii=False, default=str)
    return hashlib.sha256(text.encode("utf-8", "surrogatepass")).hexdigest()


def _queries(
    api: Orrery, workspace: str, project_id: str, window: dict[str, str], term: str
) -> dict[str, int]:
    """Counts of what a person would ask for in the runs table."""
    base: dict[str, Any] = {"project_ids": [project_id], "time_range": window, "limit": 200}
    asks: dict[str, dict[str, Any]] = {
        "all": {},
        "roots": {"root_only": True},
        "search_scenario_word": {"search": term},
        "failed": {"filter": {"op": "eq", "field": "status", "value": "error"}},
        "model_runs": {"filter": {"op": "eq", "field": "run_type", "value": "llm"}},
    }
    counts = {}
    for name, ask in asks.items():
        body = {**base, **ask}
        found = 0
        while True:
            response = api.client.post(
                "/api/v1/runs/query", json=body, headers={"x-workspace-id": workspace}
            )
            response.raise_for_status()
            page = response.json()
            found += len(page.get("items", []))
            if not page.get("next_cursor"):
                break
            body = {**body, "cursor": page["next_cursor"]}
        counts[name] = found
    return counts


def take(
    api: Orrery,
    workspace: str,
    project_id: str,
    traces: list[str],
    first_us: int,
    last_us: int,
    term: str,
    detail_limit: int | None = None,
) -> dict[str, Any]:
    """One project through every public read, offloaded payloads included.

    Run details cost three reads each. `detail_limit` keeps a large project affordable: the
    listing, trees, statistics, threads and queries stay whole, and details are read for an
    even sample of the ids. `sampled` says how many, so nobody takes it for the whole.
    """
    window = {"from": iso(first_us - MARGIN_US), "to": iso(last_us + MARGIN_US)}
    listed = api.all_runs(workspace, project_id, window["from"], window["to"])

    def whole(run_id: str) -> dict[str, Any]:
        native = api.run(workspace, run_id)
        payloads = {
            field: api.payload(workspace, run_id, field)
            for field in OFFLOADABLE
            if isinstance(native.get(field), dict) and native[field].get("offloaded")
        }
        return {
            "native": native,
            "langsmith": api.langsmith_run(workspace, run_id),
            "payloads": payloads,
        }

    # A Codex run stores about 1,900 spans; one read at a time takes minutes.
    every = sorted(str(item["id"]) for item in listed)
    ids = even_sample(every, detail_limit)
    with ThreadPoolExecutor(max_workers=READERS) as pool:
        runs = dict(zip(ids, pool.map(whole, ids), strict=True))
    stats = api.get(
        workspace,
        f"/projects/{project_id}/stats",
        **{"from": window["from"], "to": window["to"], "interval": "1h", "root_only": "false"},
    )
    response = api.client.post(
        f"/api/v1/projects/{project_id}/threads/query",
        json={"time_range": window},
        headers={"x-workspace-id": workspace},
    )
    response.raise_for_status()
    state: dict[str, Any] = canonical(
        {
            "project_id": project_id,
            "listed": sorted(listed, key=lambda item: str(item["id"])),
            "details_read": len(ids),
            "runs": runs,
            "trees": {trace: api.tree(workspace, trace) for trace in sorted(traces)},
            "stats": stats,
            "threads": response.json(),
            "queries": _queries(api, workspace, project_id, window, term),
        },
        workspace,
    )
    return state


def even_sample(ids: list[str], limit: int | None) -> list[str]:
    if limit is None or len(ids) <= limit:
        return ids
    step = len(ids) / limit
    return [ids[int(index * step)] for index in range(limit)]


def narrowed(full: dict[str, Any], sampled: dict[str, Any]) -> dict[str, Any]:
    """A whole snapshot, cut to what a sampled one read, so the two can be compared."""
    runs = {key: value for key, value in full["runs"].items() if key in sampled["runs"]}
    kept = {key: value for key, value in full.items() if key in sampled}
    return {**kept, "runs": runs}


def differences(left: Any, right: Any, path: str = "") -> list[str]:
    """JSON pointers where two snapshots disagree, smallest first."""
    if isinstance(left, dict) and isinstance(right, dict):
        found: list[str] = []
        for key in sorted(left.keys() | right.keys()):
            if key not in left or key not in right:
                found.append(f"{path}/{key}")
            else:
                found += differences(left[key], right[key], f"{path}/{key}")
        return found
    if isinstance(left, list) and isinstance(right, list):
        if len(left) != len(right):
            return [path + "/length"]
        return [
            found
            for index, (a, b) in enumerate(zip(left, right, strict=True))
            for found in differences(a, b, f"{path}/{index}")
        ]
    return [] if left == right else [path]


def run_ids(state: dict[str, Any]) -> list[str]:
    return sorted(UUID(key).hex for key in state["runs"])
