"""Scripted worker: HTTP only, no worker implementation import or LLM calls."""

import os
import re
import subprocess
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any, cast

from orrery_oracle.model.events import timestamp_us

from ..stack import ROOT, environment
from .common import Context

_LOCK = threading.RLock()
_LEASES: dict[str, dict[str, Any]] = {}


def provision() -> None:
    if "ORACLE_WORKER_TOKEN" in os.environ:
        return
    with _LOCK:
        if "ORACLE_WORKER_TOKEN" in os.environ:
            return
        # Capture directly into the environment: never expose token output to reports.
        os.environ["ORACLE_WORKER_TOKEN"] = subprocess.run(
            [
                str(ROOT / "target/debug/orrery"),
                "admin",
                "create-worker-token",
                "--name",
                "oracle-script",
            ],
            cwd=ROOT,
            env=environment(),
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        if (
            len(re.findall(r"orrw_[a-zA-Z0-9]+_[a-zA-Z0-9_-]+", os.environ["ORACLE_WORKER_TOKEN"]))
            != 1
        ):
            os.environ.pop("ORACLE_WORKER_TOKEN", None)
            raise RuntimeError("worker token command did not return exactly one token")
        os.environ["ORACLE_WORKER_TOKEN"] = cast(
            re.Match[str],
            re.search(r"orrw_[a-zA-Z0-9]+_[a-zA-Z0-9_-]+", os.environ["ORACLE_WORKER_TOKEN"]),
        ).group(0)


def wait_ready(c: Context, identity: str) -> None:
    """Wait for backoff outside the broker lock so independent jobs progress."""
    queued = c.request("GET", "/api/v1/jobs/" + identity)
    eligible_at = timestamp_us(queued["run_after"]) / 1_000_000
    while time.time() < eligible_at:
        time.sleep(max(0, min(0.2, eligible_at - time.time())))


def lease(c: Context, identity: str) -> dict[str, Any]:
    provision()
    wait_ready(c, identity)
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        with _LOCK:
            if identity in _LEASES:
                result = _LEASES.pop(identity)
                c.secrets.add(result["secret_role"])
                return result
            rows = c.request(
                "POST",
                "/api/v1/worker/jobs/lease",
                {
                    "worker_id": "oracle-script",
                    "kinds": ["evaluate_run"],
                    "max_jobs": 32,
                    "wait_seconds": 0,
                    # A cached rule job can wait through the 124-second settle budget.
                    "lease_seconds": 180,
                },
                role="ORACLE_WORKER_TOKEN",
            )["jobs"]
            for row in rows:
                _LEASES[row["id"]] = row
                # Shared broker owns all lease slots until process exit.
                c.secrets.discard(row["secret_role"])
            if identity in _LEASES:
                result = _LEASES.pop(identity)
                c.secrets.add(result["secret_role"])
                return result
        time.sleep(0.05)
    c.check("eligible job leased within 8 seconds", True, False, 11)
    raise AssertionError("unreachable")


def call(
    c: Context, job: dict[str, Any], action: str, body: dict[str, Any], status: int = 200
) -> Any:
    return c.request(
        "POST",
        f"/api/v1/worker/jobs/{job['id']}/{action}",
        {"worker_id": "oracle-script", "attempt": job["attempts"], **body},
        role="ORACLE_WORKER_TOKEN",
        status=status,
    )


@contextmanager
def synchronized() -> Iterator[None]:
    """Serialize broker observations with queue actions, not whole sequences."""
    with _LOCK:
        yield


def pending(identity: str) -> dict[str, Any] | None:
    """Deliver a lease another concurrent request obtained for this job."""
    with _LOCK:
        return _LEASES.pop(identity, None)


def forget(identity: str) -> None:
    """Drop a cancelled broker lease without retaining its credential slot."""
    with _LOCK:
        if (job := _LEASES.pop(identity, None)) is not None:
            os.environ.pop(job["secret_role"], None)
