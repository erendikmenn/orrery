"""What every drill shares: the lane, its stores, the output directory, cleanup."""

from __future__ import annotations

import base64
import os
import secrets
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .lane import Lane
from .orrery import Binary, Deployment, Process
from .stores import Stores, write_json


@dataclass
class Context:
    lane: Lane
    stores: Stores
    out: Path
    current: Binary
    previous: Binary | None
    options: dict[str, Any]
    databases: list[tuple[str, str]] = field(default_factory=list)
    processes: list[Process] = field(default_factory=list)
    cleanups: list[Callable[[], None]] = field(default_factory=list)
    timings: dict[str, float] = field(default_factory=dict)

    @property
    def prev(self) -> Binary:
        if self.previous is None:
            raise ValueError("this drill needs --previous")
        return self.previous

    def log(self, name: str) -> Path:
        return self.out / "logs" / f"{name}.log"

    def deployment(self, *, blob: str = "file", tag: str = "a", **kwargs: Any) -> Deployment:
        """Fresh Postgres and ClickHouse databases and a blob root of their own."""
        name = self.stores.new_names()
        self.stores.create_pg(name)
        self.stores.create_ch(name)
        self.databases.append(("pg", name))
        self.databases.append(("ch", name))
        if blob == "file":
            root = self.out / f"blob-{tag}"
            root.mkdir(parents=True, exist_ok=True)
            url = f"file://{root}"
        else:
            url = f"s3://{self.stores.bucket}/drills/{name}"
        return Deployment(self.stores, name, name, url, **kwargs)

    def ch_database(self) -> str:
        name = self.stores.new_names()
        self.stores.create_ch(name)
        self.databases.append(("ch", name))
        return name

    def pg_database(self, template: str | None = None) -> str:
        name = self.stores.new_names()
        self.stores.create_pg(name, template)
        self.databases.append(("pg", name))
        return name

    def start(
        self,
        deployment: Deployment,
        binary: Binary,
        name: str,
        *,
        ready_timeout: float = 180,
        ready: bool = True,
        **kwargs: Any,
    ) -> Process:
        process = deployment.start(self.lane, binary, self.log(name), **kwargs)
        self.processes.append(process)
        if ready:
            self.timings[f"ready:{name}"] = round(process.wait_ready(ready_timeout), 3)
        return process

    def run(
        self,
        deployment: Deployment,
        binary: Binary,
        name: str,
        *args: str,
        timeout: float = 1800,
        env: dict[str, str] | None = None,
    ) -> tuple[int, str]:
        started = time.monotonic()
        code, out = deployment.command(binary, *args, log=self.log(name), timeout=timeout, env=env)
        self.timings[f"command:{name}"] = round(time.monotonic() - started, 3)
        return code, out

    def save(self, name: str, value: Any) -> None:
        write_json(self.out / f"{name}.json", value)

    def close(self) -> dict[str, Any]:
        report: dict[str, Any] = {"processes": [], "databases": 0}
        for process in self.processes:
            report["processes"].append(
                {"role": process.role, "binary": process.binary.label, "exit": process.stop()}
            )
        for cleanup in reversed(self.cleanups):
            cleanup()
        if not self.options.get("keep_databases"):
            for kind, name in self.databases:
                try:
                    (self.stores.drop_pg if kind == "pg" else self.stores.drop_ch)(name)
                    report["databases"] += 1
                except Exception:
                    report.setdefault("drop_failures", []).append(f"{kind}:{name}")
        return report


def bootstrap_key() -> str:
    """A fresh `orr_<12 base32>_<base64url secret>` key for a first start."""
    alphabet = "abcdefghijklmnopqrstuvwxyz234567"
    prefix = "".join(secrets.choice(alphabet) for _ in range(12))
    secret = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip("=")
    return f"orr_{prefix}_{secret}"
