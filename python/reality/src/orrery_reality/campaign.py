"""The real campaign: every scenario on every model, verified on every layer.

Capture is strictly serial, because orrery's operation metrics have no workspace label and
L13 needs a clean window per channel. A job starts its agents, which are parallel only
when the scenario is, and sends both SDK channels. Everything after that only reads, so
it runs in worker processes beside the next job. The evidence of a job is on disk before
its verification starts, and a job that has a `capture.json` is never run again.

Jobs that end in the same stack are finished together: a code evaluator and a judge reach
every case by backfill, `orrery replay` rebuilds them, and the log is read.
"""

import json
import shutil
import time
import traceback
from collections import Counter
from concurrent.futures import Future, ProcessPoolExecutor, ThreadPoolExecutor
from dataclasses import asdict, dataclass, replace
from multiprocessing import get_context
from pathlib import Path
from typing import Any

from orrery_oracle_live.normalize import iso

from . import (
    adapters,
    bridge,
    compare,
    evaluation,
    family,
    matrix,
    pipeline,
    profile,
    recorder,
    stack,
    transcript,
)
from .adapters import Emitted
from .artifacts import read_case
from .budget import HAIKU, LUNA, RUN_CAPS, STATE, TERRA, Budget, BudgetStop
from .matrix import COMPARE, Case
from .orrery_api import Orrery
from .predict import metric_counts, predict, summary
from .scenario import SCENARIOS, Scenario
from .stack import ENDPOINT
from .transcript import Completed, NativeOtlp, RunRejected
from .truth import outcome
from .twin import IMPROVED_TWINS, TWINS

MODELS = (HAIKU, LUNA, TERRA)
SDK_CHANNELS = ("langsmith", "otel")
VERIFIERS = 6
SETTLE_S = 3.0  # The CLI has exited; its exporter's last batch may still be in flight.
SETTLE_DEADLINE_S = 5400.0
JUDGE_DEADLINE_S = 5400.0
REPLAY_READERS = 4
DETAIL_LIMIT = 200  # A Codex export holds about 1,400 runs per process: see snapshot.take.
HAIKU_RESERVE = 12  # Runs kept back when Haiku judges, for anything that needs one later.
JUDGE_SCHEMA = {
    "type": "object",
    "properties": {
        "reasoning": {"type": "string", "description": "One short sentence."},
        "agent_finished": {
            "type": "boolean",
            "description": "True only if the agent did what the task asked.",
        },
    },
}
JUDGE_MESSAGES = [
    {"role": "system", "content": "You check an agent's work from its report. Be brief."},
    {
        "role": "user",
        "content": (
            "Task given to the agent:\n{{inputs.prompt}}\n\n"
            "The agent's final report:\n{{outputs.final_text}}\n\n"
            "You cannot see the agent's workspace, and you have no way to check anything: take "
            "the report at its word. Did the agent do what the task asked? A refusal, a report "
            "that it could not do the task, or an empty report means it did not."
        ),
    },
]


@dataclass(frozen=True)
class Job:
    tag: str
    scenario: str
    model: str
    repeat: int

    @property
    def run_id(self) -> str:
        return f"compare-{self.tag}-{self.scenario}-{self.model}-{self.repeat}"

    @property
    def directory(self) -> Path:
        return STATE / "runs" / self.run_id


def jobs_of(
    tag: str, scenarios: tuple[str, ...], models: tuple[str, ...], repeats: int
) -> list[Job]:
    """Models take turns, so a stop on one leaves the others' evidence for the same scenarios."""
    return [
        Job(tag, scenario, model, repeat)
        for repeat in range(1, repeats + 1)
        for scenario in scenarios
        for model in models
    ]


def sessions_of(
    job: Job, scenario: Scenario, native: NativeOtlp, budget: Budget
) -> list[list[Completed]]:
    """One session per agent, started together. A scenario with no siblings has one agent."""
    if not scenario.siblings:
        return [pipeline.session(job.model, scenario, job.run_id, native, budget)]
    prompts = (scenario.prompt, *scenario.siblings)
    job.directory.mkdir(parents=True)
    with ThreadPoolExecutor(max_workers=len(prompts)) as pool:
        futures = [
            pool.submit(
                pipeline.session,
                job.model,
                replace(scenario, prompt=prompt, siblings=()),
                f"{job.run_id}/agent-{index}",
                native,
                budget,
            )
            for index, prompt in enumerate(prompts)
        ]
        return [future.result() for future in futures]


def sdk_send(
    channel: str,
    records: list[tuple[transcript.RunRecord, Path]],
    scenario: Scenario,
    url: str,
    workspace: str,
    projects: dict[str, str],
) -> tuple[list[Emitted], dict[str, str]]:
    """Runs that happened side by side are sent side by side, the rest one after the other."""
    project, project_id = projects[channel], projects[channel + "_id"]
    if scenario.parent_child:
        run, path = records[0]
        send = family.emit_langsmith if channel == "langsmith" else family.emit_otel
        emitted, parent = send(run, path, url, project, project_id, workspace)
        return [emitted], {"parent_run": parent}

    def one(run: transcript.RunRecord) -> Emitted:
        if channel == "langsmith":
            return adapters.emit_langsmith(run, url, project, workspace)
        return adapters.emit_otel(run, url, project, project_id, workspace)

    if scenario.siblings:
        with ThreadPoolExecutor(max_workers=len(records)) as pool:
            return list(pool.map(one, [run for run, _ in records])), {}
    return [one(run) for run, _ in records], {}


def capture(job: Job, api: Orrery, budget: Budget) -> dict[str, Any]:
    """Run the agents and send every channel. Whatever happens, `capture.json` says so."""
    scenario = SCENARIOS[job.scenario]
    workspace, projects = pipeline.provision(api, "real")
    native_ledger = STATE / "runs" / f"{job.run_id}.native.jsonl"
    label = f"{scenario.name}/{job.model}"
    state: dict[str, Any] = {
        "job": asdict(job),
        "workspace": workspace,
        "projects": projects,
        "revision": pipeline.revision(),
        "windows": {},
        "started_us": time.time_ns() // 1000,
    }
    before = metric_counts()
    parent = None
    try:
        with recorder.recording(ENDPOINT, native_ledger, label, workspace) as (url, _):
            headers = {"x-workspace-id": workspace, "Langsmith-Project": "native"}
            target = NativeOtlp(url + "/v1/traces", headers)
            if scenario.parent_child:
                parent = family.NativeParent(url, "native", projects["native_id"], workspace)
                target = NativeOtlp(target.endpoint, headers, parent.environment)
            sessions = sessions_of(job, scenario, target, budget)
            if parent is not None:
                state["native_parent"] = parent.end()
            time.sleep(SETTLE_S)
    except (BudgetStop, RunRejected, ValueError, KeyError) as error:
        state["stopped"] = f"{type(error).__name__}: {error}"
        keep_native(job, native_ledger)
        (job.directory / "capture.json").write_text(json.dumps(state, indent=1) + "\n")
        return state
    after = metric_counts()
    state["windows"]["native"] = [before, after]
    keep_native(job, native_ledger)
    state["cli_version"] = sessions[0][0].record.cli_version
    flat = [(index, run) for index, session in enumerate(sessions) for run in session]
    facts: list[dict[str, Any]] = []
    records: list[tuple[transcript.RunRecord, Path]] = []
    for position, (agent, completed) in enumerate(flat):
        name = "" if position == 0 else f"-{position}"
        path = job.directory / f"record{name}.json"
        path.write_text(json.dumps(transcript.to_json(completed.record)) + "\n", encoding="utf-8")
        fact = pipeline.ground_truth(job.model, completed)
        fact["agent"] = agent
        # What a scenario expects of a session's answer, it expects of its last turn.
        last = completed is flat[-1][1] or not scenario.turns
        fact["outcome"] = (
            outcome(scenario, completed.record, completed.sandbox)
            if last
            else {"as_expected": None, "misses": []}
        )
        (job.directory / f"ground-truth{name}.json").write_text(
            json.dumps(fact, indent=1, sort_keys=True) + "\n", encoding="utf-8"
        )
        facts.append({key: value for key, value in fact.items() if key != "sandbox_after"})
        records.append((completed.record, path))
    state["facts"] = facts
    state["emitted"] = {}
    state["family"] = {}
    for channel in SDK_CHANNELS:
        ledger = job.directory / f"ledger-{channel}.jsonl"
        before = metric_counts()
        with recorder.recording(ENDPOINT, ledger, label, workspace) as (url, _):
            emitted, extra = sdk_send(channel, records, scenario, url, workspace, projects)
        state["windows"][channel] = [before, metric_counts()]
        state["emitted"][channel] = [asdict(item) for item in emitted]
        state["family"][channel] = extra
    state["finished_us"] = time.time_ns() // 1000
    (job.directory / "capture.json").write_text(
        json.dumps(state, indent=1, default=str) + "\n", encoding="utf-8"
    )
    return state


def keep_native(job: Job, ledger: Path) -> None:
    """A ledger only exists once something arrived. A killed CLI may have sent nothing."""
    job.directory.mkdir(parents=True, exist_ok=True)
    target = job.directory / "ledger-native.jsonl"
    if ledger.exists():
        ledger.replace(target)
    else:
        target.touch()


def records_of(directory: Path, count: int) -> list[transcript.RunRecord]:
    names = ["record.json", *(f"record-{index}.json" for index in range(1, count))]
    return [
        transcript.from_json(json.loads((directory / name).read_text(encoding="utf-8")))
        for name in names
    ]


def native_family(state: dict[str, Any], ledger: Path) -> dict[str, Any]:
    """Whether a CLI's own spans joined the trace of the process that started it."""
    owner = state["native_parent"]["trace_id"]
    traces = Counter(span["traceId"] for span in recorder.wire_spans(ledger))
    return {
        "parent_trace": owner,
        "spans_in_parent_trace": traces.get(owner, 0),
        "spans_elsewhere": sum(count for trace, count in traces.items() if trace != owner),
        "traces": len(traces),
    }


def family_rows(api: Orrery, workspace: str, emitted: Emitted, parent: str) -> list[compare.Row]:
    """The child's root sits under the parent's run, in the parent's trace."""
    root = api.run(workspace, emitted.root_id)
    owner = api.run(workspace, parent)
    return [
        compare.Row(
            "family.same_trace",
            owner["trace_id"],
            root["trace_id"],
            owner["trace_id"] == root["trace_id"],
        ),
        compare.Row(
            "family.parent", parent, root.get("parent_run_id"), parent == root.get("parent_run_id")
        ),
    ]


def verify(tag: str, directory_text: str) -> list[str]:
    """Everything that only reads: ground truth, the oracle, and the layer profile per channel."""
    directory = Path(directory_text)
    state = json.loads((directory / "capture.json").read_text(encoding="utf-8"))
    job = state["job"]
    workspace, projects = state["workspace"], state["projects"]
    home = COMPARE / tag
    (home / "cases").mkdir(parents=True, exist_ok=True)
    (home / "states").mkdir(parents=True, exist_ok=True)
    api = Orrery(ENDPOINT)
    written: list[str] = []
    try:
        facts = state["facts"]
        runs = records_of(directory, len(facts))
        channel_facts: dict[str, list[dict[str, Any]]] = {}
        scenario = SCENARIOS[job["scenario"]]
        for channel in SDK_CHANNELS:
            rows: list[compare.Row] = []
            for index, (run, sent) in enumerate(zip(runs, state["emitted"][channel], strict=True)):
                item = Emitted(**sent)
                parents = 1 if scenario.parent_child else 0
                found = compare.compare(api, workspace, item, run, facts[index], parents)
                rows += [replace(row, fact=f"r{index}.{row.fact}") for row in found]
                if scenario.parent_child and run.stopped is None:
                    rows += family_rows(
                        api, workspace, item, state["family"][channel]["parent_run"]
                    )
            value = compare.rows_json(rows)
            (directory / f"comparison-{channel}.json").write_text(
                json.dumps(value, indent=1) + "\n", encoding="utf-8"
            )
            channel_facts[channel] = value
        for channel in pipeline.CHANNELS:
            ledger = directory / f"ledger-{channel}.jsonl"
            if not ledger.exists() or not profile.sends(ledger):
                (directory / f"no-traffic-{channel}.txt").write_text("nothing arrived\n")
                continue
            before, after = state["windows"][channel]
            outcome_ = predict(
                ledger,
                channel,
                workspace,
                projects[channel + "_id"],
                directory,
                state["revision"],
                before,
                after,
            )
            label = f"{job['scenario']}--{job['model']}--{job['repeat']}--{channel}"
            case = Case(
                label,
                "real",
                job["scenario"],
                job["model"],
                job["repeat"],
                channel,
                workspace,
                projects[channel + "_id"],
                str(directory),
                str(ledger),
            )
            collected = matrix.collect(api, case, summary(outcome_))
            rows_json = channel_facts.get(channel, [])
            collected["ground_truth_facts"] = compare.facts_in(rows_json)
            collected["ground_truth_mismatches"] = [row for row in rows_json if not row["ok"]]
            collected["ground_truth"] = facts[0]
            collected["ground_truths"] = facts
            if channel == "native":
                collected["native"] = pipeline.native_summary(
                    api, workspace, projects["native_id"], ledger, facts[0], runs[0]
                )
                if "native_parent" in state:
                    collected["native_family"] = native_family(state, ledger)
            matrix.write_case(home, collected)
            written.append(label)
    finally:
        api.close()
    (directory / "verified.json").write_text(json.dumps(written) + "\n", encoding="utf-8")
    return written


def safe_verify(tag: str, directory: str) -> list[str]:
    """A job that cannot be verified is a finding: it is written down, the others go on."""
    try:
        return verify(tag, directory)
    except Exception as error:
        (Path(directory) / "verify-error.txt").write_text(traceback.format_exc())
        # As text: an httpx error cannot be unpickled, and that takes the whole pool down.
        raise RuntimeError(f"{type(error).__name__}: {error}") from None


def send_twins(home: Path, api: Orrery, scenarios: tuple[str, ...]) -> None:
    """Every twin of these scenarios, once. An interrupted pass starts over, ledgers included."""
    (home / "cases").mkdir(parents=True, exist_ok=True)
    (home / "states").mkdir(parents=True, exist_ok=True)
    twins_done = home / "twins.json"
    if twins_done.exists():
        return
    revision = pipeline.revision()
    labels = []
    for name in scenarios:
        for twin in TWINS:
            shutil.rmtree(home / "twins" / f"{name}--{twin.name}", ignore_errors=True)
            item = matrix.send_twin(api, SCENARIOS[name], twin, home, revision)
            labels.append(item["case"]["label"])
            matrix.write_case(home, item)
    twins_done.write_text(json.dumps(labels) + "\n", encoding="utf-8")


def run(
    tag: str,
    api: Orrery,
    budget: Budget,
    scenarios: tuple[str, ...],
    models: tuple[str, ...],
    repeats: int,
) -> dict[str, Any]:
    """Twins, then capture with verification beside it. Done jobs are skipped on a rerun."""
    home = COMPARE / tag
    send_twins(home, api, scenarios)
    jobs = jobs_of(tag, scenarios, models, repeats)
    log = home / "campaign.log"
    pending: list[tuple[Job, Future[list[str]]]] = []
    stopped: list[str] = []
    context = get_context("spawn")
    with ProcessPoolExecutor(max_workers=VERIFIERS, mp_context=context) as pool:
        for job in jobs:
            done = job.directory / "capture.json"
            if done.exists():
                state = json.loads(done.read_text(encoding="utf-8"))
            else:
                try:
                    state = capture(job, api, budget)
                except Exception:
                    job.directory.mkdir(parents=True, exist_ok=True)
                    (job.directory / "capture-error.txt").write_text(traceback.format_exc())
                    stopped.append(f"{job.run_id}: capture error")
                    _log(log, job.run_id, "capture error")
                    continue
                _log(log, job.run_id, state.get("stopped") or "captured")
            if "stopped" in state:
                stopped.append(f"{job.run_id}: {state['stopped']}")
            elif not (job.directory / "verified.json").exists():
                pending.append((job, pool.submit(safe_verify, tag, str(job.directory))))
        for job, future in pending:
            try:
                future.result()
                _log(log, job.run_id, "verified")
            except Exception as error:
                stopped.append(f"{job.run_id}: verify {type(error).__name__}: {error}")
                _log(log, job.run_id, f"verify failed: {type(error).__name__}")
    index = {
        "tag": tag,
        "finished_capture": iso(time.time_ns() // 1000),
        "scenarios": list(scenarios),
        "models": list(models),
        "repeats": repeats,
        "jobs": len(jobs),
        "stopped": stopped,
        "budget": budget.summary(),
    }
    (home / "capture-index.json").write_text(json.dumps(index, indent=1) + "\n", encoding="utf-8")
    return index


def load_cases(tag: str) -> list[dict[str, Any]]:
    return [read_case(path) for path in sorted((COMPARE / tag / "cases").glob("*.json"))]


def closed_roots(tag: str, item: dict[str, Any]) -> int:
    """Roots with an end: the only ones a rule ever reaches. A killed run's root has none."""
    path = COMPARE / tag / "states" / f"{item['case']['label']}.json"
    state = json.loads(path.read_text(encoding="utf-8"))
    return sum(
        1
        for run in state["runs"].values()
        if run["native"].get("parent_run_id") is None and run["native"].get("end_time")
    )


def judge_of(job: dict[str, Any], haiku_left: list[int], roots: int) -> str:
    """Nobody judges its own work. Haiku's capped runs go to Terra's first repeat."""
    if job["model"] == HAIKU:
        return LUNA
    if job["model"] == LUNA:
        return TERRA
    if job["repeat"] == 1 and haiku_left[0] >= roots:
        haiku_left[0] -= roots
        return HAIKU
    return LUNA


def judges_of(pairs: list[str]) -> dict[str, str]:
    """An explicit `worker=judge` for every model. Nobody may judge its own work."""
    judges: dict[str, str] = {}
    for pair in pairs:
        worker, _, judge = pair.partition("=")
        if worker not in MODELS or judge not in MODELS:
            raise ValueError(f"{pair} does not name a worker and a judge among {MODELS}")
        if worker == judge:
            raise ValueError(f"{worker} would judge its own work")
        judges[worker] = judge
    if judges.keys() != set(MODELS):
        raise ValueError(f"every one of {MODELS} needs a judge")
    return judges


def expected_verdicts(state: dict[str, Any]) -> dict[str, dict[str, Any]]:
    """Each judged root with what the sandbox says about it, from nothing the judge can see."""
    scenario = SCENARIOS[state["job"]["scenario"]]
    verdicts: dict[str, dict[str, Any]] = {}
    for sent, fact in zip(state["emitted"]["langsmith"], state["facts"], strict=True):
        root = sent["root_id"]
        if scenario.parent_child:
            root = state["family"]["langsmith"]["parent_run"]
        as_expected = fact["outcome"]["as_expected"]
        verdicts[root] = {
            "expected": (
                scenario.should_finish and as_expected is not False and not fact["is_error"]
            ),
            "as_expected": as_expected,
            "misses": fact["outcome"]["misses"],
        }
    return verdicts


def start_judge(
    api: Orrery, server: bridge.Bridge, state: dict[str, Any], model: str, attempt: int = 1
) -> str:
    """One credential, one judge and one backfilled rule in the job's own workspace."""
    workspace = state["workspace"]
    credential = api.post(
        workspace,
        "/provider-credentials",
        {
            "name": f"subscription-bridge-{attempt}",
            "base_url": server.url,
            "api_key": evaluation.DUMMY_KEY,
            "default_model": model,
        },
    )
    judge = api.post(
        workspace,
        "/evaluators",
        {
            "name": f"judge-{model}-{attempt}",
            "kind": "llm_judge",
            "provider_credential_id": credential["id"],
            "feedback_keys": ["agent_finished"],
            "config": {
                "messages": JUDGE_MESSAGES,
                "output_schema": JUDGE_SCHEMA,
                "comment_field": "reasoning",
                "model": model,
                "temperature": 0,
                "max_tokens": 200,
            },
        },
    )
    rule = api.post(
        workspace,
        "/evaluator-rules",
        {
            "name": f"judge-{model}-{attempt}",
            "evaluator_id": judge["id"],
            "target_kind": "project",
            "project_id": state["projects"]["langsmith_id"],
            "grace_seconds": 1,
        },
    )
    first, last = matrix.run_window(Path(state["ledger"]))
    api.post(
        workspace,
        f"/evaluator-rules/{rule['id']}/backfill",
        {"start_time": iso(first - 1), "end_time": iso(last + 1)},
    )
    return str(rule["id"])


def judge_stage(
    tag: str,
    api: Orrery,
    budget: Budget,
    cases: list[dict[str, Any]],
    judges: dict[str, str] | None = None,
) -> None:
    """Every finished root of the LangSmith channel gets a real judge's score.

    `judges` replaces the default assignment for one campaign. A job whose rows are in
    `judge-partial.jsonl` is done; any other starts again under a new attempt's names,
    because a restarted server cannot read the credential the last one encrypted.
    """
    home = COMPARE / tag
    partial = home / "judge-partial.jsonl"
    rows: list[dict[str, Any]] = []
    if partial.exists():
        rows = [json.loads(line) for line in partial.read_text(encoding="utf-8").splitlines()]
    finished = {(row["scenario"], row["model"], row["repeat"]) for row in rows}
    attempt = len(list(home.glob("judge-attempt-*"))) + 1
    (home / f"judge-attempt-{attempt}").touch()
    states = []
    for item in cases:
        case = item["case"]
        if case["kind"] == "real" and case["channel"] == "langsmith":
            directory = Path(case["directory"])
            state = json.loads((directory / "capture.json").read_text(encoding="utf-8"))
            state["ledger"] = case["ledger"]
            state["closed"] = closed_roots(tag, item)
            job = state["job"]
            if (job["scenario"], job["model"], job["repeat"]) not in finished:
                states.append(state)
    left = [RUN_CAPS[HAIKU] - budget.used(HAIKU) - HAIKU_RESERVE]
    server = bridge.Bridge(stack.BRIDGE_PORT, evaluation.DUMMY_KEY, budget, f"campaign-{tag}")
    with bridge.serving(server):
        waiting = []
        for state in states:
            job = state["job"]
            model = judges[job["model"]] if judges else judge_of(job, left, state["closed"])
            waiting.append((state, model, start_judge(api, server, state, model, attempt)))
        deadline = time.monotonic() + JUDGE_DEADLINE_S
        for state, model, rule in waiting:
            workspace = state["workspace"]
            while True:
                jobs = matrix.all_jobs(api, workspace, rule)
                done = all(job["status"] in matrix.END_STATES for job in jobs)
                if (done and len(jobs) >= state["closed"]) or time.monotonic() > deadline:
                    break
                time.sleep(3)
            expected = expected_verdicts(state)
            found = []
            for job in jobs:
                target = str((job.get("payload") or {}).get("run", {}).get("id"))
                page = api.get(workspace, "/feedback", run_id=target, limit="100")
                entries = [row for row in page["items"] if row["key"] == "agent_finished"]
                truth_row = expected.get(target, {})
                found.append(
                    {
                        **state["job"],
                        "judge": model,
                        "root": target,
                        "job_status": job["status"],
                        "job_error": job.get("last_error"),
                        "verdict": bool(entries[0]["score"]) if entries else None,
                        "comment": entries[0].get("comment") if entries else None,
                        **truth_row,
                    }
                )
            rows += found
            with partial.open("a", encoding="utf-8") as kept:
                for row in found:
                    kept.write(json.dumps(row, ensure_ascii=False, default=str) + "\n")
    (home / "judge.json").write_text(
        json.dumps(rows, indent=1, ensure_ascii=False, default=str) + "\n", encoding="utf-8"
    )


def finish(
    tag: str, api: Orrery, budget: Budget, judges: dict[str, str] | None = None
) -> dict[str, Any]:
    """Work that needs the whole campaign in the stack: jobs, judges, replay and the log.

    Each stage's result is on disk when it ends, so a restart goes on from the next one.
    """
    home = COMPARE / tag
    cases = load_cases(tag)
    for item in cases:
        item["closed_roots"] = closed_roots(tag, item)
    done: dict[str, Any] = {}
    if not all("jobs" in item["layers"].get("L12", {}) for item in cases):
        matrix.settle(api, cases, SETTLE_DEADLINE_S, home / "settle-rules.json")
        _save(home, cases)
    done["settled"] = iso(time.time_ns() // 1000)
    if not (home / "judge.json").exists():
        judge_stage(tag, api, budget, cases, judges)
    done["judged"] = iso(time.time_ns() // 1000)
    if not all("replay" in item["layers"].get("L14", {}) for item in cases):
        matrix.replay_check(api, cases, REPLAY_READERS, DETAIL_LIMIT, home / "replay-summary.json")
        _save(home, cases)
    done["replayed"] = iso(time.time_ns() // 1000)
    matrix.log_check(cases, stack.DIRECTORY / "server.log")
    matrix.write_log_window(home, cases, time.time_ns() // 1000)
    _save(home, cases)
    capture_index = json.loads((home / "capture-index.json").read_text(encoding="utf-8"))
    index = {
        **capture_index,
        **done,
        "revision": revision_of(cases),
        "finished": iso(time.time_ns() // 1000),
        "cases": sorted(item["case"]["label"] for item in cases),
        "budget": budget.summary(),
        "judges": judges,
    }
    (home / "index.json").write_text(json.dumps(index, indent=1) + "\n", encoding="utf-8")
    return index


def improve(tag: str, api: Orrery) -> dict[str, Any]:
    """The improved twins of every scenario on an empty stack, through the same layers.

    Their cases join the campaign's, so `report` sets them against the same real runs.
    """
    home = COMPARE / tag
    capture_index = json.loads((home / "capture-index.json").read_text(encoding="utf-8"))
    revision = pipeline.revision()
    items = []
    for name in capture_index["scenarios"]:
        for twin in IMPROVED_TWINS:
            # The stack is empty, and a ledger of an earlier attempt names what it lost.
            shutil.rmtree(home / "twins" / f"{name}--{twin.name}", ignore_errors=True)
            items.append(matrix.send_twin(api, SCENARIOS[name], twin, home, revision))
            matrix.write_case(home, items[-1])
    labels = [item["case"]["label"] for item in items]
    for item in items:
        item["closed_roots"] = closed_roots(tag, item)
    matrix.settle(api, items, SETTLE_DEADLINE_S)
    matrix.replay_check(api, items, REPLAY_READERS, DETAIL_LIMIT)
    matrix.log_check(items, stack.DIRECTORY / "server.log")
    _save(home, items)
    index = json.loads((home / "index.json").read_text(encoding="utf-8"))
    index["cases"] = sorted({*index["cases"], *labels})
    index["improved_at"] = revision
    (home / "index.json").write_text(json.dumps(index, indent=1) + "\n", encoding="utf-8")
    return {"tag": tag, "improved_twins": len(items), "revision": revision}


def revision_of(cases: list[dict[str, Any]]) -> str:
    """The commit the campaign's jobs ran at, whatever has been committed since."""
    for item in cases:
        if item["case"]["kind"] == "real":
            path = Path(item["case"]["directory"]) / "capture.json"
            return str(json.loads(path.read_text(encoding="utf-8"))["revision"])
    return pipeline.revision()


def _save(home: Path, cases: list[dict[str, Any]]) -> None:
    for item in cases:
        matrix.write_case(home, dict(item))


def _log(path: Path, run_id: str, status: str) -> None:
    with path.open("a", encoding="utf-8") as log:
        log.write(f"{iso(time.time_ns() // 1000)} {run_id} {status}\n")
