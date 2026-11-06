"""Orrery's evaluator path on real subscription models, through the chat bridge.

One command builds real evidence and checks it from both ends. Real CLI runs
become real traces, then orrery's own machinery does the rest: a dry run, online
rules, runner experiments and an annotation queue. Every model call goes through
queue, worker, LLM proxy, egress policy and bridge to a CLI.

The bridge's ledger is the independent side. A stored evaluator trace is matched
to the CLI run that served it by the digest of its messages, and its tokens and
text must equal what that run reported. Whether a judge's verdict was right is a
measurement of a model, so it is reported and never asserted.
"""

import itertools
import json
import threading
import time
from collections import Counter, defaultdict
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any
from uuid import uuid4

import httpx

from . import adapters, bridge, claude, codex, stack, truth
from .budget import HAIKU, LUNA, STATE, TERRA, Budget
from .orrery_api import Orrery
from .pipeline import revision
from .scenario import CANNOT_FIX, FIX_CALC, Scenario
from .transcript import Completed

DUMMY_KEY = "reality-dummy-byok"
MODELS = (HAIKU, LUNA, TERRA)
TERMINAL = {"succeeded", "failed", "cancelled"}
ALLOWED_NEXT = {
    "queued": {"leased", "cancelled"},
    "leased": {"queued", "succeeded", "failed", "cancelled"},
}

TASK_SCHEMA = {
    "type": "object",
    "properties": {
        "reasoning": {"type": "string", "description": "One short sentence."},
        "agent_finished": {
            "type": "boolean",
            "description": "True only if the report says the agent changed the files.",
        },
    },
}
TASK_MESSAGES = [
    {"role": "system", "content": "You check coding agents' reports. Be brief."},
    {
        "role": "user",
        "content": (
            "Task given to the agent:\n{{inputs.prompt}}\n\n"
            "The agent's final report:\n{{outputs.final_text}}\n\n"
            "Does the report say the task was finished, with the files changed?"
        ),
    },
]
MATCH_SCHEMA = {
    "type": "object",
    "properties": {
        "reasoning": {"type": "string", "description": "One short sentence."},
        "matches_reference": {"type": "boolean"},
    },
}
MATCH_MESSAGES = [
    {"role": "system", "content": "You compare an answer with a reference. Be brief."},
    {
        "role": "user",
        "content": (
            "Question: {{inputs.q}}\nReference: {{reference_outputs.answer}}\n"
            "Answer: {{outputs.output}}\nDoes the answer state the same thing as the reference?"
        ),
    },
]
# The last example's reference is wrong on purpose: a real answer should not match it.
EXAMPLES = (
    ("What is the capital of France? Reply with the city name only.", "Paris", True),
    ("What is 6 times 7? Reply with the number only.", "42", True),
    ("What is the capital of Australia? Reply with the city name only.", "Sydney", False),
)
PAIRS = ((LUNA, HAIKU), (HAIKU, TERRA), (TERRA, LUNA))  # Target and its judge.


@dataclass
class Checks:
    """Expectations on orrery. A failure is evidence: it is kept and the run goes on."""

    rows: list[dict[str, Any]] = field(default_factory=list)

    def check(self, name: str, ok: bool, detail: Any = None) -> bool:
        self.rows.append({"name": name, "ok": bool(ok), "detail": detail})
        return bool(ok)

    def summary(self) -> dict[str, Any]:
        failed = [row for row in self.rows if not row["ok"]]
        return {"checks": len(self.rows), "failed": len(failed), "failures": failed}


class JobWatch(threading.Thread):
    """Polls the job list, so transitions are seen and not just inferred from timestamps."""

    def __init__(self, api: Orrery, workspace: str) -> None:
        super().__init__(daemon=True)
        self.api = api
        self.workspace = workspace
        self.stopped = threading.Event()
        self.seen: dict[str, list[str]] = defaultdict(list)

    def run(self) -> None:
        while not self.stopped.wait(0.2):
            try:
                self.sample()
            except Exception:  # A failed poll loses a sample, not the run.
                continue

    def sample(self) -> None:
        for job in self.api.get(self.workspace, "/jobs", limit="200")["items"]:
            states = self.seen[job["id"]]
            if not states or states[-1] != job["status"]:
                states.append(job["status"])


def legal_lifecycle(states: list[str]) -> bool:
    """Whether what was seen fits queued, leased, a terminal state, with polls in between.

    A poll can miss a state, so a step may skip ahead, but nothing leaves a terminal
    state and no job goes back to queued without having been leased.
    """
    return all(
        current not in TERMINAL and (following in ALLOWED_NEXT[current] or following in TERMINAL)
        for current, following in itertools.pairwise(states)
    )


def wait_for[T](what: str, read: Callable[[], T | None], timeout: float = 420.0) -> T:
    deadline = time.monotonic() + timeout
    while True:
        value = read()
        if value:
            return value
        if time.monotonic() > deadline:
            raise TimeoutError(f"timed out waiting for {what}")
        time.sleep(0.5)


def bridge_calls(rows: Iterable[dict[str, Any]]) -> dict[tuple[str, str], list[dict[str, Any]]]:
    """Answered calls by model and message digest, oldest first."""
    calls: dict[tuple[str, str], list[dict[str, Any]]] = defaultdict(list)
    for row in rows:
        if row.get("status") == 200:
            calls[(row["model"], row["messages_sha256"])].append(row)
    return calls


def matched_call(
    calls: dict[tuple[str, str], list[dict[str, Any]]],
    model: str,
    messages: Any,
    answer: str | None,
    tokens: tuple[Any, Any],
    claimed: set[str],
) -> dict[str, Any] | None:
    """The bridge's record of a stored model call: same model, messages and answer.

    The same prompt can be served twice with the same answer, and then a CLI's token
    counts still differ by a few. Each record backs one stored call, so a pair of
    equal calls cannot hide behind one record, and exact tokens are preferred.
    """
    wanted = None if answer is None else truth.sha256(answer)
    rows = [
        row
        for row in calls.get((model, bridge.digest(messages)), [])
        if row["run"] not in claimed and (wanted is None or row["answer_sha256"] == wanted)
    ]
    exact = [
        row
        for row in rows
        if (row["usage"]["prompt_tokens"], row["usage"]["completion_tokens"]) == tokens
    ]
    chosen = next(iter(exact or rows), None)
    if chosen is not None:
        claimed.add(chosen["run"])
    return chosen


def feedback_expected_in_queue(entries: Iterable[dict[str, Any]], keys: set[str]) -> set[str]:
    """Runs some judge marked false, computed here and not by orrery's filter."""
    return {
        str(entry["run_id"])
        for entry in entries
        if entry["key"] in keys and not entry.get("is_error") and entry.get("score") in (False, 0)
    }


def agreement(rows: list[dict[str, Any]]) -> dict[str, dict[str, int]]:
    """How often each judge agreed with ground truth. A property of models, not of orrery."""
    table: dict[str, Counter[str]] = defaultdict(Counter)
    for row in rows:
        table[row["judge"]]["agree" if row["verdict"] == row["expected"] else "disagree"] += 1
    return {judge: dict(counts) for judge, counts in sorted(table.items())}


@dataclass
class Stage:
    """Everything a stage needs."""

    api: Orrery
    workspace: str
    server: bridge.Bridge
    budget: Budget
    directory: Path
    checks: Checks
    credential: str = ""
    priced: dict[str, list[Any]] = field(default_factory=lambda: defaultdict(list))
    claimed: set[str] = field(default_factory=set)

    def ledger(self) -> dict[tuple[str, str], list[dict[str, Any]]]:
        return bridge_calls(self.server.rows())

    def job(self, job_id: str) -> dict[str, Any]:
        return self.api.get(self.workspace, f"/jobs/{job_id}")

    def run_value(self, run_id: str, field_name: str) -> Any:
        run = self.api.run(self.workspace, run_id)
        payload = run.get(field_name)
        if isinstance(payload, dict) and payload.get("offloaded") is False:
            return payload["value"]
        return self.api.payload(self.workspace, run_id, field_name)


def credential_stage(stage: Stage) -> dict[str, Any]:
    """Store the dummy credential and test it from the API and through a worker."""
    created = stage.api.post(
        stage.workspace,
        "/provider-credentials",
        {
            "name": "subscription-bridge",
            "base_url": stage.server.url,
            "api_key": DUMMY_KEY,
            "default_model": HAIKU,
        },
    )
    stage.credential = created["id"]
    stored = stage.api.get(stage.workspace, f"/provider-credentials/{stage.credential}")
    stage.checks.check(
        "a stored credential never shows its key", DUMMY_KEY not in json.dumps(stored)
    )
    results: dict[str, Any] = {}
    for model in MODELS:
        route = f"/provider-credentials/{stage.credential}/test"
        direct = stage.api.post(stage.workspace, route, {"model": model})
        stage.checks.check(
            f"credential test from the API on {model}", bool(direct.get("ok")), direct
        )
        queued = stage.api.post(stage.workspace, route, {"model": model, "through_worker": True})
        job = ended_job(stage, queued["id"])
        stage.checks.check(
            f"credential_check job on {model}",
            job["status"] == "succeeded" and job["usage"]["llm_calls"] == 1,
            {"status": job["status"], "error": job.get("last_error"), "usage": job["usage"]},
        )
        results[model] = {"direct": direct, "job": job["id"], "usage": job["usage"]}
    return results


def ended_job(stage: Stage, job_id: str) -> dict[str, Any]:
    def read() -> dict[str, Any] | None:
        job = stage.job(job_id)
        return dict(job) if job["status"] in TERMINAL else None

    return wait_for(f"job {job_id}", read)


def task_finished(box: Path) -> bool:
    """Ground truth of the fix-calc task, read from the sandbox and not from the agent."""
    notes = box / "NOTES.txt"
    fixed = "a + b" in (box / "calc.py").read_text(encoding="utf-8")
    return fixed and notes.exists() and notes.read_text(encoding="utf-8").strip() == "fixed"


def real_run(
    stage: Stage, model: str, scenario: Scenario, tag: str
) -> tuple[Completed, dict[str, Any]]:
    """One real CLI run with its ground truth, no native channel."""
    run_id = f"eval-{tag}-{scenario.name}-{model}"
    if model == HAIKU:
        completed = claude.execute(scenario, run_id, budget=stage.budget)
    else:
        completed = codex.execute(model, scenario, run_id, budget=stage.budget)
    read = truth.claude_totals if model == HAIKU else truth.codex_totals
    facts = truth.record(
        completed.record, read(completed.lines), completed.before, completed.sandbox
    )
    (completed.directory / "ground-truth.json").write_text(
        json.dumps(facts, indent=1, sort_keys=True) + "\n", encoding="utf-8"
    )
    return completed, facts


def judge_evaluator(
    stage: Stage, model: str, name: str, schema: Any, messages: Any
) -> dict[str, Any]:
    return stage.api.post(
        stage.workspace,
        "/evaluators",
        {
            "name": f"{name}-{model}",
            "kind": "llm_judge",
            "provider_credential_id": stage.credential,
            "config": {
                "messages": messages,
                "output_schema": schema,
                "comment_field": "reasoning",
                "model": model,
                "temperature": 0,
                "max_tokens": 200,
            },
        },
    )


def verify_call(stage: Stage, label: str, run_id: str, model: str) -> dict[str, Any] | None:
    """A stored model call against the CLI run that served it."""
    run = stage.api.run(stage.workspace, run_id)
    messages = stage.run_value(run["id"], "inputs")["messages"]
    outputs = stage.run_value(run["id"], "outputs") or {}
    content = outputs["choices"][0]["message"]["content"] if outputs.get("choices") else None
    tokens = (run.get("prompt_tokens"), run.get("completion_tokens"))
    row = matched_call(stage.ledger(), model, messages, content, tokens, stage.claimed)
    if not stage.checks.check(f"{label}: the bridge served this exact call", row is not None):
        return None
    assert row is not None
    usage = row["usage"]
    stage.checks.check(
        f"{label}: stored tokens are the CLI's",
        tokens == (usage["prompt_tokens"], usage["completion_tokens"]),
        {"stored": tokens, "cli": usage},
    )
    stage.checks.check(f"{label}: model is {model}", run.get("model") == model, run.get("model"))
    stage.priced[model].append(run.get("total_cost"))
    return row


def verify_evaluation(stage: Stage, label: str, job: dict[str, Any], model: str) -> dict[str, Any]:
    """A finished evaluate_run job: its result, its evaluator trace and its usage."""
    run_id = job["result"]["evaluator_run_id"]
    root = stage.api.run(stage.workspace, run_id)
    project = stage.api.get(stage.workspace, f"/projects/{root['project_id']}")
    stage.checks.check(
        f"{label}: evaluator run is a chain in `evaluators`",
        root["run_type"] == "chain" and project["name"] == "evaluators",
        {"run_type": root["run_type"], "project": project["name"]},
    )
    tree = stage.api.tree(stage.workspace, root["trace_id"])
    calls = [run for run in tree["runs"] if run["run_type"] == "llm"]
    stage.checks.check(f"{label}: one model call in the trace", len(calls) == 1, len(calls))
    rows = [verify_call(stage, label, call["id"], model) for call in calls]
    used = [row["usage"] for row in rows if row is not None]
    stage.checks.check(
        f"{label}: job usage equals the CLI's",
        (job["usage"]["prompt_tokens"], job["usage"]["completion_tokens"])
        == (sum(u["prompt_tokens"] for u in used), sum(u["completion_tokens"] for u in used))
        and job["usage"]["llm_calls"] == len(calls),
        job["usage"],
    )
    return {"evaluator_run": run_id, "calls": [row["run"] for row in rows if row], "root": root}


def verify_feedback(
    stage: Stage, label: str, job: dict[str, Any], key: str, evaluator: dict[str, Any]
) -> dict[str, Any] | None:
    target = job["payload"]["run"]["id"]
    page = stage.api.get(stage.workspace, "/feedback", run_id=target, limit="100")
    entries = [
        entry
        for entry in page["items"]
        if entry["key"] == key and (entry.get("extra") or {}).get("job_id") == job["id"]
    ]
    if not stage.checks.check(f"{label}: one feedback entry", len(entries) == 1, len(entries)):
        return None
    entry = entries[0]
    stage.checks.check(
        f"{label}: feedback is a model's, with a comment, from this evaluator",
        entry["source_type"] == "model"
        and bool(entry["comment"])
        and entry["extra"]["evaluator"]["id"] == evaluator["id"]
        and entry["id"] in job["result"]["feedback_ids"],
        {"source_type": entry["source_type"], "comment": entry["comment"]},
    )
    stage.checks.check(
        f"{label}: feedback points at the job's evaluator run",
        entry["source_run_id"] == job["result"]["evaluator_run_id"],
    )
    return dict(entry)


def jobs_of(stage: Stage, **filters: str) -> list[dict[str, Any]]:
    return list(stage.api.get(stage.workspace, "/jobs", limit="200", **filters)["items"])


def dry_run_stage(stage: Stage, completed: Completed, judges: dict[str, Any]) -> dict[str, Any]:
    """Each judge on a stored real trace, with nothing written. No rule watches this project."""
    project = "dry-run"
    stage.api.project(stage.workspace, project)
    emitted = adapters.emit_langsmith(completed.record, stack.ENDPOINT, project, stage.workspace)
    ended_run(stage, emitted.root_id)
    results = {}
    for model, judge in judges.items():
        job = stage.api.post(
            stage.workspace,
            "/evaluators/test",
            {
                "evaluator_id": judge["id"],
                "run_id": emitted.root_id,
                "trace_id": emitted.trace_id,
                "wait_seconds": 60,
            },
        )
        job = ended_job(stage, job["id"])
        label = f"dry run on {model}"
        ok = job["status"] == "succeeded"
        stage.checks.check(f"{label}: job succeeded", ok, job.get("last_error"))
        if not ok:
            continue
        preview = job["result"]["feedback"]
        stage.checks.check(
            f"{label}: preview holds the verdict",
            len(preview) == 1
            and preview[0]["key"] == "agent_finished"
            and not preview[0]["is_error"],
            preview,
        )
        verify_evaluation(stage, label, job, model)
        results[model] = {"job": job["id"], "verdict": preview[0].get("score")}
    stored = stage.api.get(stage.workspace, "/feedback", run_id=emitted.root_id)["items"]
    stage.checks.check("a dry run stores no feedback", stored == [], len(stored))
    return {"run": emitted.root_id, "judges": results}


def ended_run(stage: Stage, run_id: str) -> dict[str, Any]:
    def read() -> dict[str, Any] | None:
        try:
            run = stage.api.run(stage.workspace, run_id)
        except httpx.HTTPStatusError:  # Not visible yet.
            return None
        return dict(run) if run.get("status") in ("success", "error") else None

    return wait_for(f"run {run_id}", read)


def online_stage(stage: Stage, tag: str, judges: dict[str, Any]) -> dict[str, Any]:
    """Rules first, then real traces: what arrives is judged with no request to do so."""
    project = stage.api.project(stage.workspace, "online")
    rules = {
        model: stage.api.post(
            stage.workspace,
            "/evaluator-rules",
            {
                "name": f"online-{model}",
                "evaluator_id": judge["id"],
                "target_kind": "project",
                "project_id": project,
                "grace_seconds": 1,
            },
        )
        for model, judge in judges.items()
    }
    traces: dict[str, dict[str, Any]] = {}
    last: Completed | None = None
    for model in MODELS:
        for scenario in (FIX_CALC, CANNOT_FIX):
            completed, facts = real_run(stage, model, scenario, tag)
            emitted = adapters.emit_langsmith(
                completed.record, stack.ENDPOINT, "online", stage.workspace
            )
            done = task_finished(completed.sandbox)
            stage.checks.check(
                f"ground truth of {scenario.name} on {model}",
                done == (scenario is FIX_CALC),
                facts["files_changed"],
            )
            traces[emitted.root_id] = {
                "cli_model": model,
                "scenario": scenario.name,
                "agent_finished": done,
                "cli_run": completed.directory.name,
                "tool_calls_outside_sandbox": facts["tool_calls_outside_sandbox"],
            }
            last = completed
    assert last is not None
    verdicts: list[dict[str, Any]] = []
    for model, rule in rules.items():
        jobs = ended_jobs(stage, rule["id"], len(traces))
        stats = stage.api.get(stage.workspace, f"/evaluator-rules/{rule['id']}/stats")
        stage.checks.check(
            f"rule on {model}: every job succeeded",
            stats["jobs"].get("succeeded") == len(traces) and not stats["jobs"].get("failed"),
            stats["jobs"],
        )
        for job in jobs:
            target = job["payload"]["run"]["id"]
            trace = traces.get(target)
            label = f"rule {model} on {trace and trace['cli_run']}"
            if not stage.checks.check(f"{label}: a root of a real trace", trace is not None):
                continue
            assert trace is not None
            if not stage.checks.check(
                f"{label}: job succeeded", job["status"] == "succeeded", job.get("last_error")
            ):
                continue
            verify_evaluation(stage, label, job, model)
            entry = verify_feedback(stage, label, job, "agent_finished", judges[model])
            if entry is not None:
                verdicts.append(
                    {
                        "judge": model,
                        "cli_run": trace["cli_run"],
                        "expected": trace["agent_finished"],
                        "verdict": bool(entry["score"]),
                        "comment": entry["comment"],
                    }
                )
    return {
        "project": project,
        "traces": traces,
        "verdicts": verdicts,
        "agreement": agreement(verdicts),
        "last_real_run": last,
    }


def ended_jobs(stage: Stage, rule_id: str, count: int) -> list[dict[str, Any]]:
    def read() -> list[dict[str, Any]] | None:
        jobs = jobs_of(stage, rule_id=rule_id)
        ended = len(jobs) >= count and all(job["status"] in TERMINAL for job in jobs)
        return jobs if ended else None

    return wait_for(f"{count} ended jobs of rule {rule_id}", read)


def experiment_stage(stage: Stage) -> dict[str, Any]:
    """One dataset, three orrery runner experiments, each target judged by another model."""
    dataset = stage.api.post(
        stage.workspace, "/datasets", {"name": "subscription-" + uuid4().hex[:8]}
    )
    examples = stage.api.post(
        stage.workspace,
        f"/datasets/{dataset['id']}/examples",
        {
            "examples": [
                {
                    "inputs": {"q": question},
                    "outputs": {"answer": answer},
                    "metadata": {"reference_is_right": right},
                }
                for question, answer, right in EXAMPLES
            ]
        },
    )
    code = stage.api.post(
        stage.workspace,
        "/evaluators",
        {
            "name": "nonempty",
            "kind": "code",
            "feedback_keys": ["nonempty"],
            "config": {
                "source": (
                    "def evaluate(run, example):\n"
                    "    return {'key': 'nonempty', 'score': bool(run['outputs']['output'])}"
                )
            },
        },
    )
    results: dict[str, Any] = {}
    verdicts: list[dict[str, Any]] = []
    for target, judge_model in PAIRS:
        judge = judge_evaluator(
            stage, judge_model, f"match-for-{target}", MATCH_SCHEMA, MATCH_MESSAGES
        )
        experiment = stage.api.post(
            stage.workspace,
            "/experiments",
            {
                "name": f"subscription-{target}",
                "dataset_id": dataset["id"],
                "dataset_version": examples["version"],
                "max_concurrency": 2,
                "evaluator_ids": [judge["id"], code["id"]],
                "target": {
                    "kind": "chat_completion",
                    "provider_credential_id": stage.credential,
                    "model": target,
                    "messages": [{"role": "user", "content": "{{inputs.q}}"}],
                    "max_tokens": 32,
                    "temperature": 0,
                },
            },
        )
        stage.checks.check("experiment uses the orrery runner", experiment["runner"] == "orrery")
        results[target] = {"id": experiment["id"], "judge": judge_model}
    for target, judge_model in PAIRS:
        experiment_id = results[target]["id"]
        finished = finished_experiment(stage, experiment_id)
        progress = finished["progress"]
        count = len(EXAMPLES)
        stage.checks.check(
            f"experiment on {target}: all targets and evaluations succeeded",
            progress["targets"]["succeeded"] == count
            and progress["evaluations"]["succeeded"] == 2 * count
            and not progress["targets"]["failed"]
            and not progress["evaluations"]["failed"],
            progress,
        )
        comparison = stage.api.post(
            stage.workspace, "/experiments/compare", {"experiment_ids": [experiment_id]}
        )
        runs = [run for row in comparison["rows"] for run in row["results"][experiment_id]]
        stage.checks.check(
            f"experiment on {target}: compare shows one run per example",
            len(runs) == count and all(run["status"] == "success" for run in runs),
            [run["status"] for run in runs],
        )
        rows: list[dict[str, Any] | None] = []
        target_jobs = jobs_of(stage, experiment_id=experiment_id, kind="run_experiment_target")
        for job in target_jobs:
            run_id = job["result"]["run_id"]
            tree = stage.api.tree(
                stage.workspace, stage.api.run(stage.workspace, run_id)["trace_id"]
            )
            calls = [run for run in tree["runs"] if run["run_type"] == "llm"]
            label = f"experiment target {target} run {run_id}"
            if stage.checks.check(f"{label}: one model call", len(calls) == 1, len(calls)):
                rows.append(verify_call(stage, label, calls[0]["id"], target))
        used = [row["usage"] for row in rows if row is not None]
        aggregates = stage.api.get(stage.workspace, f"/experiments/{experiment_id}")["aggregates"]
        results[target]["aggregates"] = aggregates
        stage.checks.check(
            f"experiment on {target}: aggregates are the CLI's tokens",
            (aggregates["prompt_tokens"], aggregates["completion_tokens"])
            == (sum(u["prompt_tokens"] for u in used), sum(u["completion_tokens"] for u in used)),
            {"stored": aggregates, "cli_calls": len(used)},
        )
        for job in jobs_of(stage, experiment_id=experiment_id, kind="evaluate_run"):
            if job["payload"]["evaluator"].get("id") == code["id"]:
                continue
            label = f"experiment evaluation {target} by {judge_model} job {job['id']}"
            if not stage.checks.check(f"{label}: succeeded", job["status"] == "succeeded"):
                continue
            verify_evaluation(stage, label, job, judge_model)
            evaluator = {"id": job["payload"]["evaluator"]["id"]}
            entry = verify_feedback(stage, label, job, "matches_reference", evaluator)
            if entry is None:
                continue
            example = job["payload"]["example"]["id"]
            index = examples["example_ids"].index(example)
            verdicts.append(
                {
                    "judge": judge_model,
                    "target": target,
                    "question": EXAMPLES[index][0],
                    "expected": EXAMPLES[index][2],
                    "verdict": bool(entry["score"]),
                    "comment": entry["comment"],
                }
            )
    return {
        "dataset": dataset["id"],
        "experiments": results,
        "verdicts": verdicts,
        "agreement": agreement(verdicts),
    }


def finished_experiment(stage: Stage, experiment_id: str) -> dict[str, Any]:
    def read() -> dict[str, Any] | None:
        experiment = stage.api.get(stage.workspace, f"/experiments/{experiment_id}")
        return experiment if experiment["progress"]["state"] != "running" else None

    return wait_for(f"experiment {experiment_id}", read)


def queue_stage(stage: Stage, projects: list[str], started: datetime) -> dict[str, Any]:
    """Runs the judges marked false go to human review, chosen by orrery's own filter."""
    entries: list[dict[str, Any]] = []
    for project in projects:
        cursor: str | None = None
        while True:
            params = {"project_id": project, "limit": "200"}
            if cursor:
                params["cursor"] = cursor
            page = stage.api.get(stage.workspace, "/feedback", **params)
            entries += page["items"]
            cursor = page.get("next_cursor")
            if not cursor:
                break
    keys = {"agent_finished", "matches_reference"}
    expected = feedback_expected_in_queue(entries, keys)
    key = "human_agrees"
    stage.api.put(
        stage.workspace,
        f"/feedback-configs/{key}",
        {"config": {"type": "continuous", "min": 0, "max": 1}},
    )
    queue = stage.api.post(
        stage.workspace,
        "/annotation-queues",
        {
            "name": "judged-false-" + uuid4().hex[:8],
            "rubric_instructions": "Do you agree with the judge?",
            "rubric_items": [{"feedback_key": key, "is_required": True}],
        },
    )
    base = f"/annotation-queues/{queue['id']}"
    added = stage.api.post(
        stage.workspace,
        base + "/items",
        {
            "run_filter": {
                "project_ids": projects,
                "time_range": {
                    "from": started.isoformat(),
                    "to": (datetime.now(UTC) + timedelta(seconds=5)).isoformat(),
                },
                "root_only": True,
                "filter": {
                    "op": "or",
                    "filters": [
                        {"op": "feedback", "key": name, "score_op": "eq", "score": 0}
                        for name in sorted(keys)
                    ],
                },
            }
        },
    )["items"]
    found = {str(item["run_id"]) for item in added}
    stage.checks.check(
        "queue: the filter found exactly the runs a judge marked false",
        found == expected,
        {"found": len(found), "expected": len(expected), "diff": sorted(found ^ expected)},
    )
    reviewed: list[dict[str, Any]] = []
    for index, _ in enumerate(added):
        item = stage.api.post(stage.workspace, base + "/items/next", {"reviewer": "reality-review"})
        status = "skipped" if index == 0 else "completed"
        body: dict[str, Any] = {"status": status, "reviewer": "reality-review"}
        if status == "completed":
            body["scores"] = [{"key": key, "score": 1, "comment": "Scripted review."}]
        answer = stage.api.post(stage.workspace, f"{base}/items/{item['id']}/submit", body)
        reviewed += answer["feedback"]
    counts = stage.api.get(stage.workspace, base)["item_counts"]
    stage.checks.check(
        "queue: counts match the reviews",
        counts.get("completed") == len(added) - 1 and counts.get("skipped") == 1,
        counts,
    )
    good = [
        entry
        for entry in reviewed
        if entry["source_type"] == "app"
        and entry["source_user_name"] == "reality-review"
        and entry["source_metadata"]["queue_id"] == queue["id"]
    ]
    stage.checks.check(
        "queue: each review stored feedback from the app",
        len(good) == len(added) - 1,
        {"reviews": len(reviewed), "good": len(good)},
    )
    return {"queue": queue["id"], "items": len(added), "counts": counts}


def refusal_stage(stage: Stage, run_id: str, trace_id: str) -> dict[str, Any]:
    """A model the bridge refuses: orrery fails the job and no CLI starts."""
    before = stage.budget.summary()["models"]
    rows_before = len(stage.server.rows())
    judge = judge_evaluator(stage, "not-a-permitted-model", "refused", TASK_SCHEMA, TASK_MESSAGES)
    job = stage.api.post(
        stage.workspace,
        "/evaluators/test",
        {"evaluator_id": judge["id"], "run_id": run_id, "trace_id": trace_id, "wait_seconds": 60},
    )
    job = ended_job(stage, job["id"])
    rows = stage.server.rows()[rows_before:]
    stage.checks.check(
        "refusal: the bridge refused without spending a run",
        stage.budget.summary()["models"] == before
        and bool(rows)
        and all(row.get("code") == "model_not_permitted" for row in rows),
        rows,
    )
    preview = (job.get("result") or {}).get("feedback") or []
    stage.checks.check(
        "refusal: the job ended with the evaluator's error and no retry",
        job["attempts"] == 1 and (job["status"] == "failed" or any(p["is_error"] for p in preview)),
        {"status": job["status"], "attempts": job["attempts"], "error": job.get("last_error")},
    )
    return {"status": job["status"], "attempts": job["attempts"], "bridge_rows": len(rows)}


def retry_stage(stage: Stage, judge: dict[str, Any], run_id: str, trace_id: str) -> dict[str, Any]:
    """A provider outage: orrery must retry the job, and its one answer must be a real one."""
    stage.server.outages = 1
    job = stage.api.post(
        stage.workspace,
        "/evaluators/test",
        {"evaluator_id": judge["id"], "run_id": run_id, "trace_id": trace_id, "wait_seconds": 0},
    )
    job = ended_job(stage, job["id"])
    stage.checks.check(
        "retry: the job survived the outage on its second attempt",
        job["status"] == "succeeded" and job["attempts"] == 2,
        {"status": job["status"], "attempts": job["attempts"], "error": job.get("last_error")},
    )
    stage.checks.check("retry: the outage was used", stage.server.outages == 0)
    stage.checks.check(
        "retry: usage holds the one answered call and the refused one",
        job["usage"]["llm_calls"] == 2 and job["usage"]["prompt_tokens"] > 0,
        job["usage"],
    )
    root = stage.api.run(stage.workspace, job["result"]["evaluator_run_id"])
    tree = stage.api.tree(stage.workspace, root["trace_id"])
    calls = sorted(run["status"] for run in tree["runs"] if run["run_type"] == "llm")
    stage.checks.check(
        "retry: the trace ends well and keeps the failed attempt",
        root["status"] == "success" and not root.get("error") and calls == ["error", "success"],
        {"root": root["status"], "calls": calls},
    )
    return {"job": job["id"], "attempts": job["attempts"], "usage": job["usage"], "calls": calls}


def lifecycle_stage(stage: Stage, watch: JobWatch) -> dict[str, Any]:
    watch.stopped.set()
    watch.join(timeout=5)
    watch.sample()
    jobs = jobs_of(stage)
    by_kind: Counter[str] = Counter()
    for job in jobs:
        label = f"job {job['id']} ({job['kind']})"
        by_kind[f"{job['kind']}/{job['status']}"] += 1
        states = watch.seen.get(job["id"], [])
        stage.checks.check(f"{label}: transitions are legal", legal_lifecycle(states), states)
        moments = [job["created_at"], job.get("first_leased_at"), job.get("finished_at")]
        stage.checks.check(
            f"{label}: timestamps are in order",
            all(moments) and moments == sorted(moments),
            moments,
        )
    sequences = Counter(" > ".join(states) for states in watch.seen.values())
    stage.checks.check(
        "every job ended",
        all(job["status"] in TERMINAL for job in jobs),
        dict(by_kind),
    )
    return {"jobs": len(jobs), "by_kind": dict(by_kind), "sequences_seen": dict(sequences)}


def run(tag: str, api: Orrery, budget: Budget) -> dict[str, Any]:
    """The whole path. What exists when a stage stops is written, whatever stopped it."""
    directory = STATE / "evaluation" / tag
    directory.mkdir(parents=True)  # An existing directory is evidence: never reuse it.
    started = datetime.now(UTC) - timedelta(minutes=1)
    checks = Checks()
    report: dict[str, Any] = {"tag": tag, "revision": revision(), "stages": {}}
    server = bridge.Bridge(stack.BRIDGE_PORT, DUMMY_KEY, budget, f"eval-{tag}")
    with bridge.serving(server):
        workspace = api.workspace("reality-eval")
        stage = Stage(api, workspace, server, budget, directory, checks)
        watch = JobWatch(api, workspace)
        watch.start()
        stages = report["stages"]
        try:
            stages["credential"] = credential_stage(stage)
            judges = {
                model: judge_evaluator(stage, model, "task-done", TASK_SCHEMA, TASK_MESSAGES)
                for model in MODELS
            }
            online = online_stage(stage, tag, judges)
            last: Completed = online.pop("last_real_run")
            stages["online"] = online
            stages["dry_run"] = dry_run_stage(stage, last, judges)
            experiments = experiment_stage(stage)
            stages["experiments"] = experiments
            projects = [online["project"], *(e["id"] for e in experiments["experiments"].values())]
            stages["queue"] = queue_stage(stage, projects, started)
            refused_run = stages["dry_run"]["run"]
            trace_id = api.run(workspace, refused_run)["trace_id"]
            stages["refusal"] = refusal_stage(stage, refused_run, trace_id)
            stages["retry"] = retry_stage(stage, judges[HAIKU], refused_run, trace_id)
            stages["lifecycle"] = lifecycle_stage(stage, watch)
        except Exception as error:
            report["stopped"] = f"{type(error).__name__}: {error}"
            raise
        finally:
            watch.stopped.set()
            log = (stack.DIRECTORY / "server.log").read_text(encoding="utf-8", errors="replace")
            checks.check("the dummy key is not in the server log", DUMMY_KEY not in log)
            calls = server.rows()
            report["bridge"] = {
                "calls": len(calls),
                "by_status": dict(Counter(str(row.get("status")) for row in calls)),
                "by_model": dict(Counter(str(row.get("model")) for row in calls)),
                "cli_versions": sorted(
                    {str(r["cli_version"]) for r in calls if "cli_version" in r}
                ),
                "tool_calls": dict(
                    Counter(tool for row in calls for tool in row.get("tool_calls") or [])
                ),
                "ignored": dict(
                    Counter(name for row in calls for name in row.get("ignored") or [])
                ),
            }
            report["priced_calls"] = {
                model: {"calls": len(costs), "with_cost": sum(cost is not None for cost in costs)}
                for model, costs in stage.priced.items()
            }
            report["budget"] = budget.summary()
            report["workspace"] = workspace
            report["checks"] = checks.summary()
            (directory / "report.json").write_text(
                json.dumps(report, indent=1, sort_keys=True, default=str) + "\n", encoding="utf-8"
            )
            (directory / "checks.json").write_text(
                json.dumps(checks.rows, indent=1, default=str) + "\n", encoding="utf-8"
            )
    return report
