"""The lab's framework apps on real subscription models, through the chat bridge.

The apps run unchanged, with the lab's own reconciliation of producer against
orrery, and its usage audit against the bridge's ledger instead of the gateway's.
The bridge refuses tool definitions, so an app built on native tool calling stops
at its first request. That is a result, not something to work around: such an app
did not run on subscription models, and the report says so.
"""

import json
import os
import subprocess
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from . import bridge, stack
from .budget import HAIKU, LUNA, ROOT, STATE, TERRA, Budget
from .pipeline import revision
from .process import child_environment

# The key every lab app sends, hard-coded there. It has no value anywhere else.
LAB_KEY = "lab-local-only"
APPS = (
    "langchain",
    "langgraph",
    "openai-agents",
    "llamaindex",
    "pydantic-ai",
    "smolagents",
    "crewai",
    "raw-otel",
    "vercel",
)
PROJECTS = {"crewai": "python/lab/envs/crewai"}
APP_TIMEOUT_S = 420
AUDIT = (
    "import json, sys\n"
    "from orrery_lab.audit_usage import audit\n"
    "print(json.dumps(audit(sys.argv[2], json.load(open(sys.argv[1])))))\n"
)


@dataclass(frozen=True)
class Outcome:
    status: str
    reason: str


def classify(
    returncode: int | None, rows: list[dict[str, Any]], audit_error: str | None
) -> Outcome:
    """What an app's exit and the bridge's ledger say happened, in that order of trust."""
    refused = Counter(str(row.get("code")) for row in rows if row.get("status") != 200)
    answered = sum(row.get("status") == 200 for row in rows)
    if refused["tool_calling_unsupported"]:
        return Outcome("not_run", "needs native tool calling, which a CLI cannot hand back")
    if refused["unsupported_route"]:
        return Outcome("not_run", "calls an API the bridge does not serve, such as Responses")
    if returncode != 0:
        return Outcome("failed", f"exit {returncode} after {answered} answered calls")
    if not answered:
        return Outcome("failed", "the app exited cleanly without a model call")
    if refused:
        return Outcome("failed", f"refused calls: {dict(refused)}")
    if audit_error is not None:
        return Outcome("failed", "stored tokens differ from the CLI's: " + audit_error)
    return Outcome("worked", f"{answered} answered calls")


def environment(url: str, model: str, case: int, result: Path, storage: Path) -> dict[str, str]:
    """The lab runner's settings, built from the allowlist so no provider key is inherited."""
    return child_environment(
        {
            "ORRERY_E2E_ENDPOINT": stack.ENDPOINT,
            "ORRERY_LAB_GATEWAY": url,
            "ORRERY_LAB_MODEL": model,
            "ORRERY_LAB_CASE": str(case % 3),
            "ORRERY_LAB_RESULT": str(result),
            "CREWAI_DISABLE_TELEMETRY": "true",
            "CREWAI_DISABLE_VERSION_CHECK": "true",
            "CREWAI_STORAGE_DIR": str(storage),
            "CREWAI_TRACING_ENABLED": "false",
            "OTEL_SDK_DISABLED": "false",
            "HF_HUB_OFFLINE": "1",
            "PYTHONPATH": os.pathsep.join((str(ROOT / "python/lab"), str(ROOT / "python/e2e/src"))),
        }
    )


def lab_python(app: str) -> list[str]:
    project = PROJECTS.get(app, "python/lab")
    return ["uv", "run", "--project", project, "--locked", "--group", "test", "python"]


def command(app: str) -> list[str]:
    if app == "vercel":
        return ["node", "js/lab/app.mjs"]
    return [*lab_python(app), "-m", "orrery_lab.run_app", app]


def audit_usage(app: str, path: Path, env: dict[str, str]) -> tuple[dict[str, Any], str | None]:
    """The lab's own audit: stored leaf tokens against the calls the bridge answered."""
    done = subprocess.run(
        [*lab_python(app), "-c", AUDIT, str(path), stack.ENDPOINT],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    if done.returncode == 0:
        return json.loads(done.stdout.splitlines()[-1]), None
    return {}, done.stderr.strip().splitlines()[-1][:300]


def last_line(log: Path) -> str:
    lines = [line for line in log.read_text(errors="replace").splitlines() if line.strip()]
    return lines[-1][:300] if lines else ""


def run_app(
    server: bridge.Bridge, directory: Path, model: str, app: str, case: int
) -> dict[str, Any]:
    name = f"{model}-{app}"
    result = directory / f"{name}.json"
    log = directory / f"{name}.log"
    env = environment(server.url, model, case, result, directory / "crewai-storage")
    before = len(server.rows())
    with log.open("w") as output:
        try:
            done = subprocess.run(
                command(app),
                cwd=ROOT,
                env=env,
                stdout=output,
                stderr=output,
                timeout=APP_TIMEOUT_S,
                check=False,
            )
            returncode: int | None = done.returncode
        except subprocess.TimeoutExpired:
            returncode = None
    rows = server.rows()[before:]
    audit: dict[str, Any] = {}
    audit_error = None
    answered = [row for row in rows if row.get("status") == 200 and row.get("usage")]
    if returncode == 0 and result.exists():
        document = json.loads(result.read_text(encoding="utf-8"))
        document["calls"] = answered
        result.write_text(json.dumps(document), encoding="utf-8")
        audit, audit_error = audit_usage(app, result, env)
    outcome = classify(returncode, rows, audit_error)
    return {
        "app": app,
        "model": model,
        "status": outcome.status,
        "reason": outcome.reason,
        "exit": returncode,
        "bridge_calls": [row.get("run") for row in rows],
        "refused": dict(Counter(str(row.get("code")) for row in rows if row.get("status") != 200)),
        "tool_calls_inside_cli": sum(len(row.get("tool_calls") or []) for row in rows),
        "ignored": sorted({name for row in rows for name in row.get("ignored") or []}),
        "stream": any(row.get("stream") for row in rows),
        "usage_audit": audit,
        "last_log_line": None if outcome.status == "worked" else last_line(log),
        "artifact": str(log.relative_to(ROOT)),
    }


def run(
    tag: str,
    budget: Budget,
    apps: tuple[str, ...] = APPS,
    models: tuple[str, ...] = (HAIKU, LUNA, TERRA),
) -> dict[str, Any]:
    """Every app on every model. A failed app is a row in the report, not an abort."""
    directory = STATE / "frameworks" / tag
    directory.mkdir(parents=True)  # An existing directory is evidence: never reuse it.
    rows: list[dict[str, Any]] = []
    report: dict[str, Any] = {"tag": tag, "revision": revision(), "apps": rows}
    server = bridge.Bridge(stack.BRIDGE_PORT, LAB_KEY, budget, f"frameworks-{tag}")
    try:
        with bridge.serving(server):
            for model in models:
                for case, app in enumerate(apps):
                    rows.append(run_app(server, directory, model, app, case))
                    print(f"{model} {app}: {rows[-1]['status']}", flush=True)
    finally:
        report["budget"] = budget.summary()
        report["cli_versions"] = sorted(
            {str(row["cli_version"]) for row in server.rows() if "cli_version" in row}
        )
        report["by_status"] = dict(Counter(row["status"] for row in rows))
        (directory / "report.json").write_text(
            json.dumps(report, indent=1, sort_keys=True, default=str) + "\n", encoding="utf-8"
        )
    return report
