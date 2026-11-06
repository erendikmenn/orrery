"""Classify LIM-011 on fresh macOS release and H8 Linux processes.

Run after building both artifacts, with the isolated databases already up.
The request bytes are the same constructor as the permanent regression.
"""

from __future__ import annotations

import argparse
import json
import platform
import subprocess
import sys
import time
from contextlib import suppress
from pathlib import Path
from typing import Any

import httpx

from security.contracts import ROOT
from security.stack import Stack
from security.test_limits import deep_operation


class Probe:
    def __init__(self, stack: Stack, runtime: str) -> None:
        self.stack, self.runtime = stack, runtime
        self.directory = stack.directory / runtime
        self.directory.mkdir()
        self.port = int(stack.env["ORRERY_E2E_PORT"]) + 10
        self.endpoint = f"http://127.0.0.1:{self.port}"
        self.observations: list[dict[str, Any]] = []

    def one(self, depth: int) -> dict[str, Any]:
        directory = self.directory / f"{len(self.observations):03d}-{depth}"
        directory.mkdir()
        env = dict(self.stack.env)
        env["ORRERY_BLOB_URL"] = (directory / "blobs").as_uri()
        name = self.stack.project + "-depth"
        if self.runtime == "linux-h8":
            env.update(
                ORRERY_DATABASE_URL=f"postgres://orrery:orrery-dev@postgres:5432/{self.stack.database}",
                ORRERY_CLICKHOUSE_URL="http://clickhouse:8123",
                ORRERY_BLOB_URL="file:///var/lib/orrery/blobs",
            )
            command = [
                "docker",
                "run",
                "--name",
                name,
                "--network",
                self.stack.project + "_default",
                "--read-only",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--ulimit",
                "core=0",
                "--memory",
                "2g",
                "--cpus",
                "2",
                "--tmpfs",
                "/var/lib/orrery/blobs:uid=10001,gid=10001,mode=0700",
                "-p",
                f"127.0.0.1:{self.port}:8484",
            ]
            for key in (
                "ORRERY_DATABASE_URL",
                "ORRERY_CLICKHOUSE_URL",
                "ORRERY_CLICKHOUSE_DB",
                "ORRERY_CLICKHOUSE_DATABASE",
                "ORRERY_CLICKHOUSE_USER",
                "ORRERY_CLICKHOUSE_PASSWORD",
                "ORRERY_BLOB_URL",
                "ORRERY_MASTER_KEY",
                "ORRERY_URL_SIGNING_KEY",
                "ORRERY_LOG_FORMAT",
                "ORRERY_INGEST_MAX_BODY_BYTES",
                "ORRERY_INGEST_MAX_DECODED_BYTES",
                "ORRERY_INGEST_MAX_OPERATIONS",
            ):
                command.extend(("-e", key))
            command += ["orrery-security-h8:local", "--role", "all"]
        else:
            binary = "release" if self.runtime == "macos-release" else "debug"
            command = [
                str(ROOT / f"target/{binary}/orrery"),
                "--role",
                "all",
                "--auth",
                "api-key",
                "--listen",
                f"127.0.0.1:{self.port}",
                "--otlp-grpc-listen",
                f"127.0.0.1:{int(env['ORRERY_E2E_GRPC_PORT']) + 10}",
            ]
        result: dict[str, Any] = {"depth": depth, "post_status": None, "read_status": None}
        with (directory / "server.log").open("wb") as log:
            process = subprocess.Popen(command, cwd=ROOT, env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 60
            while True:
                if process.poll() is not None:
                    raise RuntimeError(f"depth process failed to start: {directory}")
                try:
                    if self.stack.http.get(self.endpoint + "/readyz").status_code == 200:
                        break
                except httpx.TransportError:
                    pass
                if time.monotonic() > deadline:
                    raise RuntimeError("depth process readiness deadline")
                time.sleep(0.1)
            wire = deep_operation(depth)
            identifier = json.loads(wire)["id"]
            headers = {"x-api-key": self.stack.tenants[0].keys["valid"]}
            try:
                response = self.stack.http.post(
                    self.endpoint + "/langsmith/runs",
                    content=wire,
                    headers={**headers, "content-type": "application/json"},
                )
                result["post_status"] = response.status_code
                if response.status_code == 202:
                    response = self.stack.http.get(
                        self.endpoint + "/langsmith/runs/" + identifier,
                        headers=headers,
                    )
                    result["read_status"] = response.status_code
                    if response.status_code == 200:
                        value = response.json()["inputs"]
                        levels = 1
                        while isinstance(value, dict) and set(value) == {"k"}:
                            levels += 1
                            value = value["k"]
                        result["read_depth"] = levels
                        result["roundtrip"] = levels == depth and value == 0
                result["healthy"] = (
                    self.stack.http.get(self.endpoint + "/healthz").status_code == 200
                )
            except httpx.TransportError as error:
                result["transport_error"] = type(error).__name__
                with suppress(subprocess.TimeoutExpired):
                    process.wait(timeout=5)
            result["exit_before_cleanup"] = process.poll()
        finally:
            if self.runtime == "linux-h8":
                subprocess.run(
                    ["docker", "stop", "-t", "5", name], capture_output=True, check=False
                )
            else:
                process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            if self.runtime == "linux-h8":
                state = subprocess.run(
                    ["docker", "inspect", "--format", "{{json .State}}", name],
                    capture_output=True,
                    check=False,
                )
                if state.returncode == 0:
                    result["container_state"] = json.loads(state.stdout)
                subprocess.run(["docker", "rm", "-f", name], capture_output=True, check=False)
        result["stack_overflow"] = b"stack overflow" in (directory / "server.log").read_bytes()
        self.observations.append(result)
        (self.directory / "observations.json").write_text(
            json.dumps(self.observations, indent=2) + "\n"
        )
        print(self.runtime, json.dumps(result), flush=True)
        return result

    def classify(self) -> dict[str, Any]:
        at_limit = self.one(1000)
        high, low = 1000, 1
        if at_limit.get("roundtrip"):
            low = 1000
        else:
            assert self.one(low).get("roundtrip"), "even depth 1 did not round-trip"
            while high - low > 1:
                mid = (high + low) // 2
                if self.one(mid).get("roundtrip"):
                    low = mid
                else:
                    high = mid
        repetitions = [self.one(low) for _ in range(3)]
        next_depth = [self.one(low + 1) for _ in range(3)]
        return {
            "runtime": self.runtime,
            "depth_1000": at_limit,
            "largest_accepted_in_contract_range": low,
            "boundary_repeats": repetitions,
            "boundary_plus_one": next_depth,
            "search": "binary search in 1..1000; fresh processes; three boundary confirmations",
        }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("runtime", choices=("macos-release", "linux-h8", "macos-debug"))
    args = parser.parse_args()
    sys.setrecursionlimit(10000)
    stack = Stack()
    try:
        stack.start()
        result = Probe(stack, args.runtime).classify()
        result["host"] = platform.platform()
        if args.runtime == "linux-h8":
            result["image"] = subprocess.check_output(
                [
                    "docker",
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}} {{.Architecture}}",
                    "orrery-security-h8:local",
                ],
                text=True,
            ).strip()
        path: Path = stack.directory / "depth-result.json"
        path.write_text(json.dumps(result, indent=2) + "\n")
        print("depth report:", path)
    finally:
        stack.close()


if __name__ == "__main__":
    main()
