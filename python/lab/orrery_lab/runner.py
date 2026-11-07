"""Timed local lab with application ledgers, online feedback and review observers."""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import subprocess
import time
import urllib.request
import uuid
from collections.abc import Mapping
from decimal import Decimal
from pathlib import Path
from typing import Any

import langsmith

from orrery_e2e import api, providers
from orrery_e2e.langsmith import clean_environment

from .applications import APPS
from .audit_usage import audit
from .gateway import Budget, Gateway
from .observers import Drift, resweep, scan_secrets
from .offline import offline_switches

ROOT = Path(__file__).resolve().parents[3]
# CrewAI's and Pydantic AI's dependency graphs need their own locks; every other
# Python app shares one.
PROJECTS = {
    "crewai": "python/lab/envs/crewai",
    "pydantic-ai": "python/lab/envs/pydantic-ai",
}


def app_command(app: str) -> list[str]:
    """How an app starts: Vercel's under Node, every other in its locked project."""
    if app == "vercel":
        return ["node", "js/lab/app.mjs"]
    project = PROJECTS.get(app, "python/lab")
    return [
        "uv",
        "run",
        "--project",
        project,
        "--locked",
        "--group",
        "test",
        "python",
        "-m",
        "orrery_lab.run_app",
        app,
    ]


def app_environment(
    source: Mapping[str, str],
    *,
    gateway: str,
    model: str,
    case: int,
    result: Path,
    crewai_storage: Path,
) -> dict[str, str]:
    """An app child's environment: no provider key and no inherited tracing settings."""
    env = {
        k: v
        for k, v in source.items()
        if not k.startswith(("LANGSMITH_", "LANGCHAIN_", "OTEL_"))
        and k not in {"OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY"}
    }
    env.update(
        ORRERY_LAB_GATEWAY=gateway,
        ORRERY_LAB_MODEL=model,
        ORRERY_LAB_CASE=str(case % 3),
        ORRERY_LAB_RESULT=str(result),
        **offline_switches(crewai_storage),
        PYTHONPATH=str(ROOT / "python/lab") + os.pathsep + str(ROOT / "python/e2e/src"),
    )
    return env


def controls(endpoint: str) -> tuple[Any, dict[str, Any], dict[str, Any], dict[str, Any]]:
    client = langsmith.Client(api_url=endpoint + "/langsmith", api_key=None)
    suffix = uuid.uuid4().hex[:10]
    project = api.post(endpoint, "/projects", {"name": "lab-control-" + suffix})
    evaluator = api.post(
        endpoint,
        "/evaluators",
        {
            "name": "lab-integrity-" + suffix,
            "kind": "code",
            "feedback_keys": ["lab_integrity"],
            "config": {
                "source": (
                    "def evaluate(run, example):\n"
                    "    return {'key': 'lab_integrity',"
                    " 'score': bool(run['outputs']['checked'])}"
                ),
                "timeout_seconds": 10,
            },
        },
    )
    rule = api.post(
        endpoint,
        "/evaluator-rules",
        {
            "name": "lab-rule-" + suffix,
            "evaluator_id": evaluator["id"],
            "target_kind": "project",
            "project_id": project["id"],
            "grace_seconds": 1,
        },
    )
    queue = api.post(endpoint, "/annotation-queues", {"name": "lab-review-" + suffix})
    dataset = client.create_dataset("lab-experiment-" + suffix)
    client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {"inputs": {"x": 2}, "outputs": {"answer": 4}},
            {"inputs": {"x": 3}, "outputs": {"answer": 6}},
        ],
    )
    result = langsmith.evaluate(
        lambda inputs: {"answer": inputs["x"] * 2},
        data=dataset.name,
        evaluators=[lambda run, example: {"key": "exact", "score": run.outputs == example.outputs}],
        client=client,
        experiment_prefix="lab",
        max_concurrency=1,
    )
    list(result)
    client.flush()
    experiment = client.read_project(project_name=result.experiment_name)
    page = api.get(endpoint, "/experiments", dataset_id=str(dataset.id))
    assert page["items"][0]["id"] == str(experiment.id)
    assert page["items"][0]["aggregates"]["run_count"] == 2
    return client, project, rule, queue


def observe(
    endpoint: str,
    client: Any,
    rule: dict[str, Any],
    queue: dict[str, Any],
    roots: list[str],
    final: bool,
) -> dict[str, Any]:
    with urllib.request.urlopen(endpoint + "/readyz", timeout=5) as response:
        assert response.status == 200
    stats = api.get(endpoint, f"/evaluator-rules/{rule['id']}/stats")
    assert stats["jobs"].get("failed", 0) == 0, "online evaluator failed"
    succeeded = stats["jobs"].get("succeeded", 0)
    if final:
        assert succeeded == len(roots), (succeeded, len(roots))
        for run_id in roots:
            feedback = list(
                client.list_feedback(run_ids=[uuid.UUID(run_id)], feedback_key=["lab_integrity"])
            )
            assert len(feedback) == 1
            assert feedback[0].score == 1
    counts = api.get(endpoint, f"/annotation-queues/{queue['id']}")["item_counts"]
    assert counts["completed"] == len(roots)
    return {"ready": True, "online_succeeded": succeeded, "reviewed": counts["completed"]}


def keep_server_log(output: Path) -> None:
    """A later block overwrites target/lab/server.log; each report keeps its own."""
    source = os.environ.get("ORRERY_LAB_SERVER_LOG")
    if source and Path(source).is_file():
        shutil.copyfile(source, output / "server.log")


def failure_reason(error: Exception, log: Path) -> str:
    """The child's last log line, or the observer's own error, for the report."""
    lines = [line for line in log.read_text(errors="replace").splitlines() if line.strip()]
    if isinstance(error, (RuntimeError, subprocess.TimeoutExpired)) and lines:
        return lines[-1][:300]
    return f"{type(error).__name__}: {error}"[:300]


def per_app(
    apps: list[str], results: list[dict[str, Any]], failures: list[dict[str, Any]]
) -> dict[str, dict[str, Any]]:
    summary = {}
    for app in apps:
        done = [result for result in results if result["app"] == app]
        calls = [call for result in done for call in result["calls"]]
        summary[app] = {
            "passed": len(done),
            "failed": sum(failure["app"] == app for failure in failures),
            "runs": sum(len(result["runs"]) for result in done),
            "calls": len(calls),
            "prompt_tokens": sum(call["usage"]["prompt_tokens"] for call in calls),
            "completion_tokens": sum(call["usage"]["completion_tokens"] for call in calls),
            "usd": str(sum((Decimal(call["usd"]) for call in calls), Decimal(0))),
        }
    return summary


def spend(calls: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Calls, tokens and USD per provider/model that actually served them."""
    summary: dict[str, dict[str, Any]] = {}
    for call in calls:
        row = summary.setdefault(
            f"{call['provider']}/{call['model']}",
            {"calls": 0, "prompt_tokens": 0, "completion_tokens": 0, "usd": Decimal(0)},
        )
        row["calls"] += 1
        row["prompt_tokens"] += call["usage"]["prompt_tokens"]
        row["completion_tokens"] += call["usage"]["completion_tokens"]
        row["usd"] += Decimal(call["usd"])
    return {key: {**row, "usd": str(row["usd"])} for key, row in summary.items()}


def main() -> int:
    clean_environment()
    parser = argparse.ArgumentParser()
    parser.add_argument("--duration", type=float, default=1800)
    parser.add_argument("--interval", type=float, default=60)
    parser.add_argument("--budget", default="0.10")
    parser.add_argument("--continue-on-error", action="store_true")
    parser.add_argument("--apps", default=",".join([*APPS, "vercel"]))
    parser.add_argument("--output", default="target/lab/" + str(int(time.time())))
    args = parser.parse_args()
    if any(not math.isfinite(value) or value <= 0 for value in (args.duration, args.interval)):
        parser.error("duration and interval must be positive and finite")
    requested_apps = args.apps.split(",")
    if not set(requested_apps) <= {*APPS, "vercel"} or len(set(requested_apps)) != len(
        requested_apps
    ):
        parser.error("apps must be unique admitted application names")
    output = (ROOT / args.output).resolve()
    if not output.is_relative_to(ROOT / "target/lab"):
        parser.error("output must stay under target/lab in this checkout")
    output.mkdir(parents=True, exist_ok=False)
    endpoint = os.environ["ORRERY_E2E_ENDPOINT"]
    budget = Budget(args.budget)
    gateway = Gateway(
        int(os.environ.get("ORRERY_LAB_PROVIDER_PORT", "24600")), budget, output / "usage.jsonl"
    )
    try:
        config = gateway.public_config()
    except providers.NoProvider:
        gateway.server_close()
        (output / "report.json").write_text(
            json.dumps({"status": "skipped", "reason": "no usable provider", "usd": "0"})
        )
        print("lab skipped: no usable provider", flush=True)
        return 0
    gateway.thread.start()
    client, project, rule, queue = controls(endpoint)
    roots: list[str] = []
    results: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    alarms: list[dict[str, Any]] = []
    started = time.monotonic()
    checks: list[dict[str, Any]] = []
    server_pid = os.environ.get("ORRERY_LAB_SERVER_PID")
    drift = Drift(endpoint, int(server_pid) if server_pid else None)

    def alarm(observer: str, cycle: int, detail: str) -> None:
        if not args.continue_on_error:
            raise AssertionError(f"{observer}: {detail}")
        alarms.append({"observer": observer, "cycle": cycle, "detail": detail})
        print(f"lab alarm observer={observer} cycle={cycle} {detail}", flush=True)

    def run_app(cycle: int, app: str) -> None:
        path = output / f"{cycle}-{app}.json"
        env = app_environment(
            os.environ,
            gateway=f"http://127.0.0.1:{gateway.server_port}/v1",
            model=config["model"],
            case=cycle,
            result=path,
            crewai_storage=output / "crewai-storage",
        )
        budget.start_run()
        before = len(budget.calls)
        with (output / f"{cycle}-{app}.log").open("w") as log:
            process = subprocess.run(
                app_command(app),
                env=env,
                cwd=ROOT,
                stdout=log,
                stderr=log,
                timeout=120,
                check=False,
            )
        if process.returncode != 0:
            raise RuntimeError(f"{app} failed: inspect {output.name}/{cycle}-{app}.log")
        result = json.loads(path.read_text())
        result["calls"] = budget.calls[before:]
        assert result["calls"], "app made no real LLM call"
        result["usage_audit"] = audit(endpoint, result)
        path.write_text(json.dumps(result, indent=2))
        results.append(result)
        root_id = uuid.uuid4()

        @langsmith.traceable(name="lab-observation")
        def recorded(app: str = app, result: dict[str, Any] = result) -> dict[str, Any]:
            return {"checked": True, "app": app, "runs": len(result["runs"])}

        with langsmith.tracing_context(enabled=True, client=client, project_name=project["name"]):
            recorded(langsmith_extra={"run_id": root_id})
        client.flush()
        roots.append(str(root_id))
        base = f"/annotation-queues/{queue['id']}"
        api.post(endpoint, base + "/items", {"run_ids": [str(root_id)]})
        item = api.post(endpoint, base + "/items/next", {"reviewer": "lab-observer"})
        api.post(
            endpoint,
            base + f"/items/{item['id']}/submit",
            {"status": "completed", "reviewer": "lab-observer", "scores": []},
        )
        print(
            f"lab app={app} runs={len(result['runs'])} "
            f"calls={len(result['calls'])} usd={budget.spent}",
            flush=True,
        )

    def report(status: str, **fields: Any) -> dict[str, Any]:
        document = {
            "status": status,
            "elapsed_seconds": time.monotonic() - started,
            "requested_seconds": args.duration,
            "cycles": cycle,
            "apps": per_app(requested_apps, results, failures),
            "failures": failures,
            "alarms": alarms,
            "drift": drift.report(),
            "observers": checks,
            "provider_calls": len(budget.calls),
            "spend": spend(budget.calls),
            "usd": str(budget.spent),
            "budget_usd": str(budget.limit),
            "results": results,
            **fields,
        }
        (output / "report.json").write_text(json.dumps(document, indent=2))
        return document

    cycle = 0
    try:
        while True:
            for app in requested_apps:
                try:
                    run_app(cycle, app)
                except Exception as error:
                    if not args.continue_on_error:
                        raise
                    reason = failure_reason(error, output / f"{cycle}-{app}.log")
                    failures.append({"cycle": cycle, "app": app, "reason": reason})
                    print(f"lab app={app} cycle={cycle} failed: {reason}", flush=True)
            try:
                checks.append(observe(endpoint, client, rule, queue, roots, False))
            except AssertionError as error:
                alarm("controls", cycle, str(error)[:300])
            for detail in drift.sample():
                alarm("drift", cycle, detail)
            cycle += 1
            remaining = args.duration - (time.monotonic() - started)
            if remaining <= 0:
                break
            # Reserve the final two minutes for observer settlement; do not
            # launch work that cannot finish inside the requested block.
            delay = remaining if remaining < 120 else min(args.interval, remaining)
            time.sleep(delay)
            if time.monotonic() - started >= args.duration:
                break
        deadline = time.monotonic() + 120
        while True:
            try:
                checks.append(observe(endpoint, client, rule, queue, roots, True))
                break
            except AssertionError as error:
                if time.monotonic() >= deadline:
                    alarm("settlement", cycle, str(error)[:300])
                    break
                time.sleep(2)
        try:
            sweep = resweep(endpoint, results)
        except (AssertionError, api.ApiError) as error:
            sweep = {}
            alarm("resweep", cycle, str(error)[:300])
        for detail in drift.sample():
            alarm("drift", cycle, detail)
        if drift.samples[-1]["budget_reserved"]:
            alarm("drift", cycle, "memory budget still reserved at idle")
        keep_server_log(output)
        files = [path for path in output.rglob("*") if path.is_file()]
        hygiene = scan_secrets(files)
        for hit in hygiene["hits"]:
            alarm("secrets", cycle, f"{hit['secret']} ({hit['encoding']}) in {hit['file']}")
        status = "failed" if failures or alarms else "passed"
        report(status, resweep=sweep, secret_scan=hygiene)
        print(f"lab {status} report={output.relative_to(ROOT)} usd={budget.spent}", flush=True)
        return int(status == "failed")
    except Exception as error:
        # Persist accounting even when an observer, child or cap stops the block.
        keep_server_log(output)
        report("failed", reason=type(error).__name__)
        raise
    finally:
        gateway.shutdown()
        gateway.server_close()
        client.close()


if __name__ == "__main__":
    raise SystemExit(main())
