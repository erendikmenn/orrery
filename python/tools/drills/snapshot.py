"""API snapshots of a deployment and their comparison.

A snapshot reads, in local mode, every project, run (list and detail), trace,
feedback, dataset with its examples and versions, experiment, annotation queue and
provider credential through `/api/v1`, and sessions, runs, feedback, datasets and
examples through the LangSmith-compatible routes. Each read keeps its status, so a
route an older binary lacks is recorded, not guessed.

Comparison is field by field: a key only the later snapshot has is an addition
(a documented additive change of the newer binary), a lost key or a changed value
is a difference. Signed URLs carry an expiry, so their query is dropped.
"""

from __future__ import annotations

import datetime
import hashlib
import json
import re
from concurrent.futures import ThreadPoolExecutor
from typing import Any

from .orrery import request

WIDE_RANGE = {"from": "2000-01-01T00:00:00Z", "to": "2100-01-01T00:00:00Z"}
_TODAY = datetime.datetime.now(datetime.UTC).replace(hour=0, minute=0, second=0, microsecond=0)
#: Stats buckets are bounded: 60 daily buckets around the day the process started.
STATS_QUERY = (
    f"from={(_TODAY - datetime.timedelta(days=30)).strftime('%Y-%m-%dT%H:%M:%SZ')}"
    f"&to={(_TODAY + datetime.timedelta(days=30)).strftime('%Y-%m-%dT%H:%M:%SZ')}&interval=1d"
)
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
#: Fields a read computes from the clock at read time, never from stored data.
CLOCK_FIELDS = frozenset({"now", "served_at"})


def _pages(port: int, path: str, *, body: dict[str, Any] | None = None) -> tuple[int, Any]:
    """Every page of a list read that answers {items, next_cursor}."""
    items: list[Any] = []
    cursor = None
    for _ in range(10_000):
        if body is None:
            sep = "&" if "?" in path else "?"
            status, page = request(port, path + (f"{sep}cursor={cursor}" if cursor else ""))
        else:
            payload = dict(body, **({"cursor": cursor} if cursor else {}))
            status, page = request(port, path, method="POST", body=payload)
        if status != 200:
            return status, page
        if not isinstance(page, dict) or "items" not in page:
            return status, page
        items.extend(page["items"])
        cursor = page.get("next_cursor")
        if not cursor:
            return 200, items
    raise RuntimeError("pagination did not end")


def _read(port: int, path: str) -> dict[str, Any]:
    status, body = request(port, path)
    return {"status": status, "body": body}


def snapshot(port: int, *, run_details: int | None = None) -> dict[str, Any]:
    """Every read above; `run_details` caps per-run detail reads per project."""
    snap: dict[str, Any] = {}

    def put(key: str, status: int, body: Any) -> None:
        snap[key] = {"status": status, "body": body}

    status, projects = _pages(port, "/api/v1/projects")
    put("projects", status, projects)
    detail_paths: list[str] = []
    trace_ids: set[str] = set()
    if status == 200:
        for project in projects:
            pid = project["id"]
            detail_paths += [
                f"/api/v1/projects/{pid}",
                f"/api/v1/projects/{pid}/stats?{STATS_QUERY}",
            ]
            status, runs = _pages(
                port,
                "/api/v1/runs/query",
                body={"project_ids": [pid], "time_range": WIDE_RANGE, "limit": 200},
            )
            put(f"runs:{project['name']}", status, runs)
            if status == 200:
                chosen = runs if run_details is None else runs[:run_details]
                for run in chosen:
                    detail_paths.append(f"/api/v1/runs/{run['id']}?trace_id={run['trace_id']}")
                    trace_ids.add(run["trace_id"])
            detail_paths.append(f"/api/v1/feedback?project_id={pid}")
    detail_paths += [f"/api/v1/traces/{tid}" for tid in sorted(trace_ids)]
    for path in (
        "/api/v1/datasets",
        "/api/v1/experiments",
        "/api/v1/annotation-queues",
        "/api/v1/provider-credentials",
        "/api/v1/evaluators",
        "/api/v1/evaluator-rules",
        "/api/v1/workspaces",
    ):
        status, items = _pages(port, path)
        put(path, status, items)
        if path == "/api/v1/datasets" and status == 200:
            for dataset in items:
                did = dataset["id"]
                detail_paths += [
                    f"/api/v1/datasets/{did}/examples",
                    f"/api/v1/datasets/{did}/versions",
                    f"/langsmith/examples?dataset={did}",
                ]
        if path == "/api/v1/annotation-queues" and status == 200:
            detail_paths += [f"/api/v1/annotation-queues/{q['id']}/items" for q in items]
    status, sessions = request(port, "/langsmith/sessions?limit=100")
    put("ls:sessions", status, sessions)
    if status == 200 and isinstance(sessions, list):
        for session in sessions:
            status, runs = request(
                port,
                "/langsmith/runs/query",
                method="POST",
                body={"session": [session["id"]], "limit": 100},
            )
            put(f"ls:runs:{session['name']}", status, runs)
    for path in ("/langsmith/datasets?limit=100", "/langsmith/feedback?limit=100"):
        put("ls:" + path.split("?")[0], *request(port, path))

    def fetch(path: str) -> tuple[str, dict[str, Any]]:
        if "/examples" in path or path.endswith("/items") or "/feedback?" in path:
            status, body = _pages(port, path)
            return path, {"status": status, "body": body}
        return path, _read(port, path)

    with ThreadPoolExecutor(max_workers=8) as pool:
        for path, entry in pool.map(fetch, detail_paths):
            snap[path] = entry
    normalized: dict[str, Any] = normalize(snap)
    return normalized


def normalize(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: _url(normalize(v)) for k, v in value.items() if k not in CLOCK_FIELDS}
    if isinstance(value, list):
        return [normalize(v) for v in value]
    return value


LISTENER = re.compile(r"^http://127\.0\.0\.1:\d+")
SIGNED_PATH = re.compile(r"/attachments/[A-Za-z0-9_.=-]{40,}")


def _url(value: Any) -> Any:
    """Links name the listener that served them and carry signed, expiring tokens:
    a restored or upgraded process listens elsewhere and signs anew."""
    if isinstance(value, str) and value.startswith(("http://", "https://")):
        value = LISTENER.sub("http://<listener>", value)
        value = SIGNED_PATH.sub("/attachments/<signed>", value)
        if "?" in value:
            value = value.split("?", 1)[0] + "?<signed>"
    return value


def digest(snap: dict[str, Any]) -> str:
    return hashlib.sha256(
        json.dumps(snap, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


CURSOR = re.compile(r"^runs\d+\.(.+)$")


def documented(path: str, before: Any, after: Any) -> str | None:
    """Why a changed value is a documented change of the newer binary, if it is."""
    numbers = (int, float)
    if (
        re.search(r"latency_p\d+_ms$", path)
        and isinstance(before, numbers)
        and isinstance(after, numbers)
        and abs(before - after) <= 0.0005 + 1e-9
    ):
        return "G4: latency quantiles are rounded to 1 us (data-model 13, D18)"
    if isinstance(before, str) and isinstance(after, str):
        a, b = CURSOR.match(before), CURSOR.match(after)
        if a and b and a.group(1) == b.group(1):
            return "opaque run cursor: same position under a newer token version"
    return None


def _pattern(path: str) -> str:
    return UUID.sub("<id>", re.sub(r"\[\d+\]", "[]", path))


def diff(before: Any, after: Any, *, limit: int = 50) -> dict[str, Any]:
    """Additions, removals and changes from `before` to `after`."""
    additions: set[str] = set()
    removals: list[str] = []
    changes: list[dict[str, Any]] = []
    known: dict[str, int] = {}
    new_routes: list[str] = []

    def walk(a: Any, b: Any, path: str) -> None:
        if isinstance(a, dict) and isinstance(b, dict):
            for key in a:
                if key in b:
                    walk(a[key], b[key], f"{path}.{key}")
                else:
                    removals.append(f"{path}.{key}")
            for key in b:
                if key not in a:
                    additions.add(_pattern(f"{path}.{key}"))
        elif isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
            for index, (x, y) in enumerate(zip(a, b, strict=True)):
                walk(x, y, f"{path}[{index}]")
        elif a != b:
            reason = documented(path, a, b)
            if reason:
                known[reason] = known.get(reason, 0) + 1
            else:
                changes.append({"path": path, "before": _short(a), "after": _short(b)})

    for key in before:
        if key not in after:
            removals.append(key)
            continue
        old, new = before[key], after[key]
        if old["status"] != 200 and new["status"] == 200:
            new_routes.append(_pattern(key))
            continue
        walk(old, new, key)
    for key in after:
        if key not in before:
            additions.add(_pattern(key))
    return {
        "equal": not removals and not changes,
        "additions": sorted(additions),
        "new_routes": sorted(set(new_routes)),
        "removals": removals[:limit],
        "removal_count": len(removals),
        "changes": changes[:limit],
        "change_count": len(changes),
        "documented_changes": known,
    }


def _short(value: Any) -> Any:
    text = json.dumps(value, sort_keys=True, default=str)
    return value if len(text) <= 300 else text[:300] + "..."


def restrict(snap: dict[str, Any], keys: set[str]) -> dict[str, Any]:
    return {k: v for k, v in snap.items() if k in keys}


def stable_snapshot(port: int, *, timeout: float = 120, **kwargs: Any) -> dict[str, Any]:
    """Snapshots until two in a row are equal: what was written is all visible."""
    import time

    deadline = time.monotonic() + timeout
    previous = snapshot(port, **kwargs)
    while True:
        time.sleep(2)
        current = snapshot(port, **kwargs)
        if current == previous:
            return current
        if time.monotonic() > deadline:
            raise RuntimeError("the snapshot did not settle")
        previous = current
