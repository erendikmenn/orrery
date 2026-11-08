"""One real run through every channel: CLI, native export, both SDKs, ground truth, oracle."""

import json
import subprocess
import time
from collections import Counter
from pathlib import Path
from typing import Any

from orrery_oracle_live.normalize import iso

from orrery_oracle.ledger import attempts, decode

from . import adapters, claude, codex, compare, recorder, transcript, truth
from .budget import HAIKU, ROOT, Budget
from .orrery_api import Orrery
from .predict import metric_counts, predict, summary
from .scenario import Scenario
from .stack import ENDPOINT
from .transcript import Completed, NativeOtlp, RunRecord

CHANNELS = ("langsmith", "otel", "native")
PROMPT_ATTRIBUTES = ("gen_ai.usage.input_tokens", "input_tokens")
OUTPUT_ATTRIBUTES = ("gen_ai.usage.output_tokens", "output_tokens")


def revision() -> str:
    done = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True
    )
    return done.stdout.strip()


def execute(
    model: str, scenario: Scenario, run_id: str, native: NativeOtlp | None, budget: Budget
) -> Completed:
    return session(model, scenario, run_id, native, budget)[0]


def session(
    model: str, scenario: Scenario, run_id: str, native: NativeOtlp | None, budget: Budget
) -> list[Completed]:
    """Every turn of one session, one record each."""
    if model == HAIKU:
        return claude.session(scenario, run_id, native=native, budget=budget)
    return codex.session(model, scenario, run_id, native=native, budget=budget)


def ground_truth(model: str, completed: Completed) -> dict[str, Any]:
    totals = (
        truth.claude_totals(completed.lines, completed.earlier_cost)
        if model == HAIKU
        else truth.codex_totals(completed.lines, completed.earlier)
    )
    return truth.record(completed.record, totals, completed.before, completed.sandbox)


def unacknowledged(ledger: Path) -> list[str]:
    """Sends that orrery did not accept: a channel with any of these did not arrive."""
    rows = attempts(decode(ledger.read_text(encoding="utf-8")))
    return [
        f"{row['method']} {row['path']}: {row.get('status')}" for row in rows if not row["acked"]
    ]


def native_summary(
    api: Orrery,
    workspace: str,
    project_id: str,
    ledger: Path,
    facts: dict[str, Any],
    run: RunRecord,
) -> dict[str, Any]:
    """Compare the third party's own wire with orrery. Spans sent must all be runs stored."""
    margin = 60_000_000
    start, end = iso(run.started_us - margin), iso(run.ended_us + margin)
    runs = api.all_runs(workspace, project_id, start, end)
    spans = recorder.wire_spans(ledger)
    own = [run for run in runs if run.get("run_type") in ("llm", "embedding")]
    tokens = facts["tokens"]
    stored_prompt = sum(int(run.get("prompt_tokens") or 0) for run in own)
    stored_output = sum(int(run.get("completion_tokens") or 0) for run in own)
    return {
        "spans_sent": len(spans),
        "traces_sent": len({span["traceId"] for span in spans}),
        "runs_stored": len(runs),
        "traces_stored": len({run["trace_id"] for run in runs}),
        "run_types": dict(Counter(str(run.get("run_type")) for run in runs)),
        "top_names": Counter(str(run.get("name")) for run in runs).most_common(12),
        "model_runs": len(own),
        "truth_model_calls": facts["model_calls"],
        "stored_prompt_tokens": stored_prompt,
        "truth_prompt_tokens": tokens["prompt_tokens"],
        "stored_output_tokens": stored_output,
        "truth_output_tokens": tokens["output_tokens"],
        "wire_prompt_tokens": recorder.wire_tokens(spans, PROMPT_ATTRIBUTES),
        "wire_output_tokens": recorder.wire_tokens(spans, OUTPUT_ATTRIBUTES),
    }


def channels(
    run: RunRecord,
    facts: dict[str, Any],
    directory: Path,
    api: Orrery,
    workspace: str,
    projects: dict[str, str],
    native_ledger: Path | None,
    native_metrics: tuple[dict[str, int], dict[str, int]] | None,
    scenario_name: str,
) -> dict[str, Any]:
    """Send one recorded run through both SDKs, then compare all three channels."""
    result: dict[str, Any] = {}
    label = f"{scenario_name}/{run.model}"
    before = metric_counts()
    ledger = directory / "ledger-langsmith.jsonl"
    with recorder.recording(ENDPOINT, ledger, label, workspace) as (url, _):
        emitted = adapters.emit_langsmith(run, url, projects["langsmith"], workspace)
    after = metric_counts()
    emissions = {"langsmith": (emitted, ledger, before, after)}
    before = after
    ledger = directory / "ledger-otel.jsonl"
    with recorder.recording(ENDPOINT, ledger, label, workspace) as (url, _):
        emitted = adapters.emit_otel(run, url, "otel", projects["otel_id"], workspace)
    after = metric_counts()
    emissions["otel"] = (emitted, ledger, before, after)
    tag = revision()
    for name, (sent, path, start, end) in emissions.items():
        failed = unacknowledged(path)
        rows = compare.compare(api, workspace, sent, run, facts)
        mismatches = [row for row in compare.rows_json(rows) if not row["ok"]]
        (directory / f"comparison-{name}.json").write_text(
            json.dumps(compare.rows_json(rows), indent=1) + "\n", encoding="utf-8"
        )
        outcome = predict(path, name, workspace, projects[name + "_id"], directory, tag, start, end)
        result[name] = {
            "unacknowledged": failed,
            "facts_checked": len(rows),
            "facts_matching": len(rows) - len(mismatches),
            "mismatches": mismatches,
            "oracle": summary(outcome),
        }
    if native_ledger is not None and native_metrics is not None:
        result["native"] = {
            "unacknowledged": unacknowledged(native_ledger),
            **native_summary(api, workspace, projects["native_id"], native_ledger, facts, run),
        }
        outcome = predict(
            native_ledger,
            "native",
            workspace,
            projects["native_id"],
            directory,
            tag,
            *native_metrics,
        )
        result["native"]["oracle"] = summary(outcome)
    return result


def provision(api: Orrery, name: str) -> tuple[str, dict[str, str]]:
    """A workspace of its own, with one project per channel."""
    workspace = api.workspace(name)
    projects = {channel: channel for channel in CHANNELS}
    for channel in CHANNELS:
        projects[channel + "_id"] = api.project(workspace, channel)
    return workspace, projects


def run_once(
    model: str,
    scenario: Scenario,
    run_id: str,
    api: Orrery,
    budget: Budget,
    provisioned: tuple[str, dict[str, str]] | None = None,
) -> dict[str, Any]:
    """A full real run. The summary is written before it is returned, whatever it says."""
    workspace, projects = provisioned or provision(api, "reality")
    ledger_dir = budget.directory / "runs" / run_id
    native_ledger = ledger_dir.parent / f"{run_id}.native.jsonl"
    before = metric_counts()
    label = f"{scenario.name}/{model}"
    with recorder.recording(ENDPOINT, native_ledger, label, workspace) as (url, _):
        headers = {"x-workspace-id": workspace, "Langsmith-Project": "native"}
        completed = execute(
            model, scenario, run_id, NativeOtlp(url + "/v1/traces", headers), budget
        )
        time.sleep(3)  # The CLI has exited; its exporter's last batch may still be in flight.
    native_ledger = native_ledger.rename(completed.directory / "ledger-native.jsonl")
    after = metric_counts()
    directory = completed.directory
    facts = ground_truth(model, completed)
    (directory / "record.json").write_text(
        json.dumps(transcript.to_json(completed.record)) + "\n", encoding="utf-8"
    )
    (directory / "ground-truth.json").write_text(
        json.dumps(facts, indent=1, sort_keys=True) + "\n", encoding="utf-8"
    )
    result = channels(
        completed.record,
        facts,
        directory,
        api,
        workspace,
        projects,
        native_ledger,
        (before, after),
        scenario.name,
    )
    outcome = {
        "run_id": run_id,
        "model": model,
        "scenario": scenario.name,
        "workspace": workspace,
        "ground_truth": {key: value for key, value in facts.items() if key != "sandbox_after"},
        "channels": result,
    }
    (directory / "summary.json").write_text(
        json.dumps(outcome, indent=1, sort_keys=True, default=str) + "\n", encoding="utf-8"
    )
    return outcome
