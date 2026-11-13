"""Run the compat matrix (RB 6, RC-7): every cell's core suite against this tree.

    scripts/compat.sh [--only <cell id prefix> ...] [--out <dir>]
    (python -m tools.drills.compat)

Cells come from `python/compat/matrix.toml`. Each gets an environment of its own
under `target/compat/envs/<cell>` (a uv venv with its Python and SDK, or a pnpm
install with its Node), its installed packages and their declared licenses are
recorded, and its suite runs against one orrery (`--role all`, local mode) on the
lane's stores. The report (`report.json`, `report.md`) lists every cell and check;
a failure not in the xfail map, an xfail that passed or more than ten xfail cells
fails the run (exit 1).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from .lane import ROOT, base_env, check_disk, load_lane
from .orrery import Deployment, current, git
from .stores import Stores, write_json

COMPAT = ROOT / "python/compat"
JS_COMPAT = ROOT / "js/compat"
ENVS = ROOT / "target/compat/envs"
MAX_XFAIL_CELLS = 10
#: Licenses that may not reach even a test environment (AGENTS.md).
FORBIDDEN = re.compile(r"\b(A?GPL|SSPL|BUSL|Business Source|Elastic License)\b", re.I)
LICENSES = """
import importlib.metadata as m, json
out = []
for d in m.distributions():
    meta = d.metadata
    classifiers = [c for c in (meta.get_all("Classifier") or []) if c.startswith("License")]
    out.append({"name": meta["Name"], "version": d.version,
                "license": meta.get("License-Expression") or (meta.get("License") or "")[:80],
                "classifiers": classifiers})
print(json.dumps(sorted(out, key=lambda p: p["name"].lower())))
"""


@dataclass
class Cell:
    id: str
    kind: str  # python, js, otel-python, otel-js
    runtime: str
    packages: list[str]
    env: dict[str, str] = field(default_factory=dict)
    exporter: str = ""


def cells(matrix: dict[str, Any]) -> list[Cell]:
    out: list[Cell] = []
    py = matrix["python"]
    for version in [py["pinned"], *py["versions"]]:
        out.append(
            Cell(
                f"py-{version}-py{py['python']}", "python", py["python"], [f"langsmith=={version}"]
            )
        )
    for runtime in py["pythons"]:
        for version in py["pythons_sdk"]:
            out.append(
                Cell(f"py-{version}-py{runtime}", "python", runtime, [f"langsmith=={version}"])
            )
    for name, variant in py["variants"].items():
        extra = f"[{variant['extra']}]" if "extra" in variant else ""
        out.append(
            Cell(
                f"py-{py['pinned']}-py{py['python']}-{name}",
                "python",
                py["python"],
                [f"langsmith{extra}=={py['pinned']}"],
                dict(variant.get("env", {})),
            )
        )
    js = matrix["js"]
    for version in [js["pinned"], *js["versions"]]:
        out.append(
            Cell(f"js-{version}-node{js['node']}", "js", js["node"], [f"langsmith@{version}"])
        )
    for node in js["nodes"]:
        for version in js["nodes_sdk"]:
            out.append(Cell(f"js-{version}-node{node}", "js", node, [f"langsmith@{version}"]))
    otel = matrix["otel_python"]
    for version in otel["versions"]:
        for exporter in otel["exporters"]:
            packages = [
                f"opentelemetry-sdk=={version}",
                f"opentelemetry-exporter-otlp-proto-http=={version}",
                f"opentelemetry-exporter-otlp-proto-grpc=={version}",
            ]
            if exporter == "http-json":
                packages.append("opentelemetry-exporter-otlp-json-http")
            out.append(
                Cell(
                    f"otel-py-{version}-{exporter}",
                    "otel-python",
                    otel["python"],
                    packages,
                    exporter=exporter,
                )
            )
    for exporter in matrix["otel_js"]["exporters"]:
        out.append(
            Cell(
                f"otel-js-{exporter}",
                "otel-js",
                matrix["otel_js"]["node"],
                [
                    "@opentelemetry/api",
                    "@opentelemetry/sdk-trace-base",
                    "@opentelemetry/exporter-trace-otlp-proto",
                    "@opentelemetry/exporter-trace-otlp-http",
                    "@opentelemetry/exporter-trace-otlp-grpc",
                    "@grpc/grpc-js",
                ],
                exporter=exporter,
            )
        )
    return out


def split_spec(spec: str) -> tuple[str, str]:
    """`name@version` (a scope's leading `@` kept) into name and version."""
    scope = "@" if spec.startswith("@") else ""
    name, _, version = spec.removeprefix("@").partition("@")
    return scope + name, version or "latest"


def run(
    args: list[str],
    log: Path,
    *,
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
    timeout: float = 1800,
) -> int:
    with log.open("ab") as out:
        return subprocess.run(
            args,
            cwd=cwd,
            env={**base_env(), **(env or {})},
            stdout=out,
            stderr=subprocess.STDOUT,
            timeout=timeout,
            check=False,
        ).returncode


def tool_env() -> dict[str, str]:
    return {
        "UV_PYTHON_INSTALL_DIR": str(ROOT / "target/compat/python"),
        "FNM_DIR": str(ROOT / "target/compat/fnm"),
    }


def prepare(cell: Cell, log: Path) -> dict[str, Any]:
    home = ENVS / cell.id
    stamp = home / ".ready"
    if cell.kind in ("python", "otel-python"):
        python = home / "bin/python"
        if not stamp.exists():
            shutil.rmtree(home, ignore_errors=True)
            if run(["uv", "venv", "--python", cell.runtime, str(home)], log, env=tool_env()):
                raise RuntimeError("uv venv failed")
            if run(
                ["uv", "pip", "install", "--python", str(python), *cell.packages],
                log,
                env=tool_env(),
            ):
                raise RuntimeError("uv pip install failed")
            stamp.touch()
        listing = subprocess.run(
            [str(python), "-c", LICENSES],
            capture_output=True,
            text=True,
            check=True,
            env=base_env(),
        ).stdout
        return {"python": str(python), "packages": json.loads(listing)}
    if not stamp.exists():
        shutil.rmtree(home, ignore_errors=True)
        home.mkdir(parents=True)
        if run(["fnm", "install", cell.runtime], log, env=tool_env()):
            raise RuntimeError("fnm install failed")
        dependencies = dict(split_spec(spec) for spec in cell.packages)
        # Install scripts stay off: no cell needs one (protobufjs's is optional).
        (home / "pnpm-workspace.yaml").write_text(
            "allowBuilds:\n  protobufjs: false\nstrictDepBuilds: false\n"
        )
        (home / "package.json").write_text(
            json.dumps(
                {
                    "name": f"compat-{cell.id}",
                    "private": True,
                    "type": "module",
                    "dependencies": dependencies,
                },
                indent=2,
            )
        )
        # The cell's own pnpm-workspace.yaml holds its settings, so no --ignore-workspace.
        if run(["pnpm", "install", "--silent"], log, cwd=home):
            raise RuntimeError("pnpm install failed")
        stamp.touch()
    script = "core.mjs" if cell.kind == "js" else "otlp.mjs"
    shutil.copy(JS_COMPAT / script, home / script)
    packages = []
    for manifest in sorted(
        (home / "node_modules/.pnpm").glob("*/node_modules/*/package.json")
    ) + sorted((home / "node_modules/.pnpm").glob("*/node_modules/@*/*/package.json")):
        try:
            data = json.loads(manifest.read_text())
        except ValueError:
            continue
        license_value = data.get("license") or data.get("licenses")
        packages.append(
            {
                "name": data.get("name"),
                "version": data.get("version"),
                "license": json.dumps(license_value)[:80],
            }
        )
    unique = {(p["name"], p["version"]): p for p in packages}
    return {"dir": str(home), "packages": sorted(unique.values(), key=lambda p: str(p["name"]))}


def execute(
    cell: Cell, prepared: dict[str, Any], endpoint: str, grpc: str, out: Path
) -> dict[str, Any]:
    result_file = out / "cells" / f"{cell.id}.json"
    log = out / "logs" / f"{cell.id}.log"
    started = time.monotonic()
    if cell.kind == "python":
        args = [
            prepared["python"],
            str(COMPAT / "core_suite.py"),
            "--endpoint",
            endpoint,
            "--out",
            str(result_file),
        ]
        code = run(args, log, env=cell.env, timeout=900)
    elif cell.kind == "otel-python":
        args = [
            prepared["python"],
            str(COMPAT / "otlp_suite.py"),
            "--endpoint",
            endpoint,
            "--grpc",
            grpc,
            "--exporter",
            cell.exporter,
            "--out",
            str(result_file),
        ]
        code = run(args, log, timeout=300)
    else:
        script = "core.mjs" if cell.kind == "js" else "otlp.mjs"
        args = [
            "fnm",
            "exec",
            f"--using={cell.runtime}",
            "node",
            script,
            "--endpoint",
            endpoint,
            "--out",
            str(result_file),
        ]
        if cell.kind == "otel-js":
            args += ["--grpc", f"http://{grpc}", "--exporter", cell.exporter]
        code = run(args, log, env=tool_env(), cwd=Path(prepared["dir"]), timeout=900)
    report: dict[str, Any] = {"exit": code, "seconds": round(time.monotonic() - started, 1)}
    if result_file.exists():
        report.update(json.loads(result_file.read_text()))
    return report


def classify(cell: Cell, report: dict[str, Any], xfail: dict[str, str]) -> dict[str, Any]:
    checks = report.get("checks") or {
        "suite": {"status": report.get("status", "failed"), "error": report.get("error")}
    }
    outcome: dict[str, Any] = {"passed": [], "xfail": {}, "failed": {}, "xpassed": []}
    for name, check in checks.items():
        key = f"{cell.id}/{name}"
        listed = xfail.get(key) or xfail.get(cell.id)
        if check["status"] == "passed":
            outcome["passed"].append(name)
            if listed:
                outcome["xpassed"].append(name)
        elif listed:
            outcome["xfail"][name] = listed
        else:
            outcome["failed"][name] = check.get("error") or check.get("missing") or check["status"]
    if not checks:
        outcome["failed"]["suite"] = "no result"
    return outcome


def main(argv: list[str] | None = None) -> int:
    for name in (
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENROUTER_API_KEY",
        "LANGSMITH_API_KEY",
        "LANGCHAIN_API_KEY",
        "LANGSMITH_ENDPOINT",
    ):
        os.environ.pop(name, None)
    parser = argparse.ArgumentParser(
        prog="compat", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--only", nargs="*", default=[])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--parallel", type=int, default=4)
    args = parser.parse_args(argv)
    matrix = tomllib.loads((COMPAT / "matrix.toml").read_text())
    xfail: dict[str, str] = matrix.get("xfail", {})
    selected = [c for c in cells(matrix) if not args.only or c.id.startswith(tuple(args.only))]
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    out = (args.out or ROOT / "target/compat/runs") / f"compat-{stamp}"
    (out / "logs").mkdir(parents=True)
    (out / "cells").mkdir()
    print(f"compat: {out}", flush=True)
    check_disk()
    lane = load_lane()
    stores = Stores(lane)
    stores.up()
    name = stores.new_names()
    stores.create_pg(name)
    stores.create_ch(name)
    blob = out / "blob"
    blob.mkdir()
    deployment = Deployment(stores, name, name, f"file://{blob}")
    server = deployment.start(lane, current(), out / "logs/orrery.log")
    report: dict[str, Any] = {
        "git_head": git("rev-parse", "HEAD"),
        "dirty_paths": git("status", "--porcelain").splitlines(),
        "started_at": stamp,
        "cells": {},
    }
    try:
        server.wait_ready(180)
        prepared: dict[str, dict[str, Any]] = {}
        for cell in selected:
            try:
                prepared[cell.id] = prepare(cell, out / "logs" / f"{cell.id}.prepare.log")
            except Exception as error:
                prepared[cell.id] = {"error": f"{type(error).__name__}: {error}"}
        grpc = f"127.0.0.1:{server.grpc_port}"

        def one(cell: Cell) -> tuple[str, dict[str, Any]]:
            env = prepared[cell.id]
            if "error" in env:
                result: dict[str, Any] = {"status": "failed", "error": env["error"]}
            else:
                result = execute(cell, env, server.endpoint, grpc, out)
            outcome = classify(cell, result, xfail)
            forbidden = [
                p
                for p in env.get("packages", [])
                if FORBIDDEN.search(
                    json.dumps(p.get("license")) + json.dumps(p.get("classifiers", []))
                )
            ]
            return cell.id, {
                "kind": cell.kind,
                "runtime": cell.runtime,
                "packages_requested": cell.packages,
                "env": sorted(cell.env),
                "result": result,
                "outcome": outcome,
                "installed": len(env.get("packages", [])),
                "forbidden_licenses": forbidden,
            }

        with ThreadPoolExecutor(max_workers=args.parallel) as pool:
            for cell_id, entry in pool.map(one, selected):
                report["cells"][cell_id] = entry
                print(
                    f"compat: {cell_id}: failed={sorted(entry['outcome']['failed'])} "
                    f"xfail={sorted(entry['outcome']['xfail'])}",
                    flush=True,
                )
                write_json(
                    out / "installed" / f"{cell_id}.json", prepared[cell_id].get("packages", [])
                )
    finally:
        server.stop()
        stores.drop_pg(name)
        stores.drop_ch(name)
    cells_out = report["cells"]
    xfail_cells = sorted(c for c, e in cells_out.items() if e["outcome"]["xfail"])
    failed = sorted(c for c, e in cells_out.items() if e["outcome"]["failed"])
    xpassed = sorted(c for c, e in cells_out.items() if e["outcome"]["xpassed"])
    licensed = sorted(c for c, e in cells_out.items() if e["forbidden_licenses"])
    report["summary"] = {
        "cells": len(cells_out),
        "passed": len(cells_out) - len(failed) - len(set(xfail_cells) - set(failed)),
        "failed_cells": failed,
        "xfail_cells": xfail_cells,
        "xpassed_cells": xpassed,
        "forbidden_license_cells": licensed,
        "xfail_cap_met": len(xfail_cells) <= MAX_XFAIL_CELLS,
    }
    write_json(out / "report.json", report)
    lines = ["| Cell | Runtime | Passed | Xfail | Failed |", "| --- | --- | ---: | --- | --- |"]
    for cell_id, entry in sorted(cells_out.items()):
        outcome = entry["outcome"]
        lines.append(
            f"| {cell_id} | {entry['runtime']} | {len(outcome['passed'])} | "
            f"{', '.join(sorted(outcome['xfail'])) or '-'} | "
            f"{', '.join(sorted(outcome['failed'])) or '-'} |"
        )
    (out / "report.md").write_text("\n".join(lines) + "\n")
    print(json.dumps(report["summary"], indent=2), flush=True)
    ok = not failed and not xpassed and not licensed and report["summary"]["xfail_cap_met"]
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
