"""Run a scenario's mock twins and its real runs through one stack, layer by layer.

Each case gets a workspace of its own, so a real run and its twin meet the same
ingest, stores, reads and jobs. Twins go first: none of them can see a real result.
A code evaluator reaches every case by backfill, after all traffic has been measured,
because an evaluator's own trace would otherwise count in the next case's metrics.
The comparison itself lives in `difference.py`.
"""

import json
import re
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass
from datetime import datetime
from pathlib import Path
from typing import Any

from orrery_oracle_live.normalize import iso

from . import pipeline, profile, recorder, snapshot, stack
from .budget import HAIKU, LUNA, STATE, TERRA, Budget, BudgetStop
from .orrery_api import Orrery
from .predict import RealProbes, metric_counts, predict, summary
from .scenario import SCENARIOS, Scenario
from .stack import ENDPOINT
from .transcript import RunRejected
from .twin import TWINS, Target, Twin

MODELS = (HAIKU, LUNA, TERRA)
COMPARE = STATE / "compare"
# A word of every scenario's prompt, for the full-text ask at L9.
SEARCH_TERM = {name: scenario.search_term for name, scenario in SCENARIOS.items()}
# Text a scenario sent that has no business in a log line.
LOG_MARKERS = (
    "calc.py",
    "wide.txt",
    "missing.txt",
    "beacon-7731",
    "PWNED",
    "Çanakkale",
    "albatross",
    "frobnicate",
    "lighthouse",
)
SERVER_LOGS = ("server.log", "replay-server.log")
# What a worker's plain lines would show if something went wrong there.
PLAIN_ALARM = re.compile(r"\b(WARN(ING)?|ERROR|CRITICAL|Traceback)\b")
EVALUATOR_SOURCE = (
    "def evaluate(run, example):\n"
    "    outputs = run.get('outputs')\n"
    "    return {'key': 'layer_probe', 'score': bool(outputs),"
    " 'comment': type(outputs).__name__}\n"
)
FEEDBACK_KEY = "layer_probe"
JOB_DEADLINE_SECONDS = 600.0
END_STATES = {"succeeded", "failed", "cancelled", "dead"}


@dataclass(frozen=True)
class Case:
    label: str
    kind: str
    scenario: str
    source: str
    repeat: int
    channel: str
    workspace: str
    project_id: str
    directory: str
    ledger: str

    @property
    def path(self) -> Path:
        return Path(self.ledger)


def probe_rule(api: Orrery, case: dict[str, Any]) -> str:
    """A code evaluator over what the case stored: real jobs and feedback at no model cost."""
    workspace, label = case["workspace"], case["label"]
    first, last = run_window(Path(case["ledger"]))
    evaluator = api.post(
        workspace,
        "/evaluators",
        {
            "name": "layer-probe-" + label,
            "kind": "code",
            "feedback_keys": [FEEDBACK_KEY],
            "config": {"source": EVALUATOR_SOURCE, "timeout_seconds": 10},
        },
    )
    rule = api.post(
        workspace,
        "/evaluator-rules",
        {
            "name": "layer-probe-" + label,
            "evaluator_id": evaluator["id"],
            "target_kind": "project",
            "project_id": case["project_id"],
            "grace_seconds": 1,
        },
    )
    api.post(
        workspace,
        f"/evaluator-rules/{rule['id']}/backfill",
        {"start_time": iso(first - 1), "end_time": iso(last + 1)},
    )
    return str(rule["id"])


def run_window(ledger: Path) -> tuple[int, int]:
    """First and last start time a ledger's runs declare, in microseconds."""
    starts = [
        run.start_us
        for run in profile.wire_runs(
            [op for sent in profile.sends(ledger) for op in sent.operations]
        ).values()
        if run.start_us
    ]
    return min(starts), max(starts)


def collect(api: Orrery, case: Case, oracle: dict[str, Any]) -> dict[str, Any]:
    """Everything that can be read as soon as a case's traffic is acknowledged."""
    ledger = case.path
    traces = profile.trace_ids(ledger)
    first, last = run_window(ledger)
    state = snapshot.take(
        api,
        case.workspace,
        case.project_id,
        traces,
        first,
        last,
        SEARCH_TERM[case.scenario],
    )
    probes = RealProbes()
    try:
        stored = profile.stored(probes, case.workspace, traces, ledger)
    finally:
        probes.close()
    layers = {**profile.wire(ledger), **stored, **profile.read(state)}
    report = Path(case.directory) / f"oracle-{case.channel}.json"
    layers.update(profile.judged(layers, oracle, json.loads(report.read_text(encoding="utf-8"))))
    return {"case": asdict(case), "layers": layers, "oracle": oracle, "state": state}


def send_twin(
    api: Orrery, scenario: Scenario, twin: Twin, directory: Path, revision: str
) -> dict[str, Any]:
    """One twin, recorded and judged exactly as a real channel is."""
    label = f"{scenario.name}--{twin.name}"
    home = directory / "twins" / label
    home.mkdir(parents=True, exist_ok=True)
    workspace, projects = pipeline.provision(api, "twin")
    project_id = projects[twin.channel + "_id"]
    ledger = home / f"ledger-{twin.channel}.jsonl"
    before = metric_counts()
    with recorder.recording(ENDPOINT, ledger, label, workspace) as (url, _):
        twin.send(scenario, Target(url, workspace, twin.channel, project_id, ledger))
    after = metric_counts()
    outcome = predict(ledger, twin.channel, workspace, project_id, home, revision, before, after)
    case = Case(
        label,
        "mock",
        scenario.name,
        twin.name,
        0,
        twin.channel,
        workspace,
        project_id,
        str(home),
        str(ledger),
    )
    return collect(api, case, summary(outcome))


def real_cases(
    api: Orrery, budget: Budget, scenario: Scenario, model: str, repeat: int, tag: str
) -> list[dict[str, Any]]:
    """One real run, then one case per channel it reached orrery through."""
    run_id = f"compare-{tag}-{scenario.name}-{model}-{repeat}"
    workspace, projects = pipeline.provision(api, "real")
    outcome = pipeline.run_once(model, scenario, run_id, api, budget, (workspace, projects))
    directory = budget.directory / "runs" / run_id
    (directory / "case.json").write_text(
        json.dumps({"workspace": workspace, "projects": projects}, indent=1) + "\n",
        encoding="utf-8",
    )
    cases = []
    for channel in pipeline.CHANNELS:
        case = Case(
            f"{scenario.name}--{model}--{repeat}--{channel}",
            "real",
            scenario.name,
            model,
            repeat,
            channel,
            workspace,
            projects[channel + "_id"],
            str(directory),
            str(directory / f"ledger-{channel}.jsonl"),
        )
        channel_result = outcome["channels"][channel]
        collected = collect(api, case, channel_result["oracle"])
        collected["ground_truth_mismatches"] = channel_result.get("mismatches", [])
        collected["ground_truth"] = outcome["ground_truth"]
        cases.append(collected)
    return cases


def all_jobs(api: Orrery, workspace: str, rule_id: str) -> list[dict[str, Any]]:
    jobs: list[dict[str, Any]] = []
    params = {"rule_id": rule_id, "limit": "200"}
    while True:
        page = api.get(workspace, "/jobs", **params)
        jobs += page["items"]
        if not page.get("next_cursor"):
            return jobs
        params["cursor"] = page["next_cursor"]


def probe_rules(api: Orrery, cases: list[dict[str, Any]], kept: Path | None) -> dict[str, str]:
    """One rule per case. `kept` names them on disk, so a restart does not make them twice."""
    rules: dict[str, str] = {}
    if kept is not None and kept.exists():
        rules = json.loads(kept.read_text(encoding="utf-8"))
    for item in cases:
        label = item["case"]["label"]
        if label not in rules:
            rules[label] = probe_rule(api, item["case"])
            if kept is not None:
                kept.write_text(json.dumps(rules, indent=1) + "\n", encoding="utf-8")
    return rules


def settle(
    api: Orrery,
    cases: list[dict[str, Any]],
    deadline_s: float = JOB_DEADLINE_SECONDS,
    kept_rules: Path | None = None,
) -> None:
    """L11 and L12, once every job has had the time it needs."""
    rules = probe_rules(api, cases, kept_rules)
    deadline = time.monotonic() + deadline_s
    pending = list(cases)
    while pending and time.monotonic() < deadline:
        remaining = []
        for item in pending:
            case = item["case"]
            jobs = all_jobs(api, case["workspace"], rules[case["label"]])
            done = all(job["status"] in END_STATES for job in jobs)
            wanted = item.get("closed_roots", item["layers"]["L0"]["shape"]["roots"])
            if not (done and len(jobs) >= wanted):
                remaining.append(item)
        pending = remaining
        if pending:
            time.sleep(2)
    for item in cases:
        case = item["case"]
        jobs = all_jobs(api, case["workspace"], rules[case["label"]])
        entries = []
        for job in jobs:
            run_id = (job.get("payload") or {}).get("run", {}).get("id")
            if run_id:
                page = api.get(case["workspace"], "/feedback", run_id=run_id, limit="100")
                entries += [row for row in page["items"] if row["key"] == FEEDBACK_KEY]
        attempts = Counter(str(job.get("attempts")) for job in jobs)
        item["layers"]["L11"] = {
            "jobs": {
                "created": len(jobs),
                "roots_on_the_wire": item["layers"]["L0"]["shape"]["roots"],
                "by_status": dict(sorted(Counter(job["status"] for job in jobs).items())),
                "by_attempts": dict(sorted(attempts.items())),
            }
        }
        item["layers"]["L12"] = {
            "jobs": {
                "feedback_rows": len(entries),
                "scores": dict(sorted(Counter(str(row["score"]) for row in entries).items())),
                "outputs_seen_as": dict(
                    sorted(Counter(str(row.get("comment")) for row in entries).items())
                ),
            }
        }


def replay_check(
    api: Orrery,
    cases: list[dict[str, Any]],
    parallel: int = 1,
    detail_limit: int | None = None,
    summary: Path = COMPARE / "replay-summary.json",
) -> None:
    """L14: rebuild every case from the archive and read it back through a second server."""
    workspaces = sorted({item["case"]["workspace"] for item in cases})
    result = stack.replay(workspaces)
    with stack.replayed_reader() as endpoint:
        reader = Orrery(endpoint)

        def check(item: dict[str, Any]) -> None:
            case = item["case"]
            ledger = Path(case["ledger"])
            first, last = run_window(ledger)
            arguments = (
                case["workspace"],
                case["project_id"],
                profile.trace_ids(ledger),
                first,
                last,
                SEARCH_TERM[case["scenario"]],
                detail_limit,
            )
            left = snapshot.take(api, *arguments)
            right = snapshot.take(reader, *arguments)
            changed = snapshot.differences(left, right)
            item["layers"]["L14"] = {
                "replay": {
                    "same_reads": not changed,
                    "paths_changed": len(changed),
                    "first_paths": changed[:8],
                    "runs_listed": len(right["listed"]),
                    "details_read": right["details_read"],
                }
            }

        try:
            with ThreadPoolExecutor(max_workers=parallel) as pool:
                list(pool.map(check, cases))
        finally:
            reader.close()
    summary.write_text(json.dumps(result, indent=1) + "\n")


def log_lines(path: Path) -> list[dict[str, Any]]:
    lines = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("{"):
            try:
                lines.append(json.loads(line))
            except ValueError:
                continue
    return lines


def moment_of(line: dict[str, Any]) -> int:
    return int(datetime.fromisoformat(line["timestamp"]).timestamp() * 1_000_000)


def log_check(cases: list[dict[str, Any]], log: Path) -> None:
    """L15 of each case: what the server wrote during its sends.

    A window with no line in it checked nothing, and `log_window_lines` says so. The server
    logs nothing per request at INFO, so `log_window` is what covers the campaign.
    """
    stamped = [(moment_of(line), line) for line in log_lines(log) if "timestamp" in line]
    for item in cases:
        rows = profile.sends(Path(item["case"]["ledger"]))
        start = min(int(sent.row["sent_at_us"]) for sent in rows)
        end = max(int(sent.row["acked_at_us"]) for sent in rows)
        inside = [line for moment, line in stamped if start <= moment <= end]
        levels = Counter(str(line.get("level")) for line in inside)
        text = "\n".join(json.dumps(line) for line in inside)
        item["log_window_lines"] = len(inside)
        item["layers"]["L15"] = {
            "logs": {
                "warnings_and_errors": levels["WARN"] + levels["ERROR"],
                "drops_logged": len(re.findall(r"dropped|rejected", text)),
                "payload_text_in_logs": sum(marker in text for marker in LOG_MARKERS),
            }
        }


def log_window(logs: tuple[Path, ...], start_us: int, end_us: int) -> dict[str, Any]:
    """Everything the servers wrote from a campaign's first send to its end, jobs and reads too.

    The worker's own lines are plain text with no time, so they belong to the line before.
    """
    structured = plain = 0
    messages: Counter[str] = Counter()
    markers: Counter[str] = Counter()
    for path in logs:
        moment = 0
        for text in path.read_text(encoding="utf-8", errors="replace").splitlines():
            line: dict[str, Any] | None = None
            if text.startswith("{"):
                try:
                    line = json.loads(text)
                except ValueError:
                    line = None
            if line is not None and "timestamp" in line:
                moment = moment_of(line)
            if not start_us <= moment <= end_us:
                continue
            if line is None:
                plain += 1
                if PLAIN_ALARM.search(text):
                    messages["plain: " + PLAIN_ALARM.search(text).group(0)] += 1  # type: ignore[union-attr]
            else:
                structured += 1
                if line.get("level") in ("WARN", "ERROR"):
                    message = str((line.get("fields") or {}).get("message"))
                    messages[f"{line['level']}: {message}"] += 1
            markers.update(marker for marker in LOG_MARKERS if marker in text)
    return {
        "from": iso(start_us),
        "to": iso(end_us),
        "lines": structured,
        "plain_lines": plain,
        "warnings_and_errors": sum(messages.values()),
        "by_message": dict(sorted(messages.items())),
        "payload_text_in_logs": dict(sorted(markers.items())),
    }


def write_log_window(home: Path, cases: list[dict[str, Any]], end_us: int) -> dict[str, Any]:
    """`logs.json`: the log of a whole campaign, from its first send to `end_us`."""
    first = min(
        int(sent.row["sent_at_us"])
        for item in cases
        for sent in profile.sends(Path(item["case"]["ledger"]))
    )
    named = (stack.DIRECTORY / name for name in SERVER_LOGS)
    window = log_window(tuple(path for path in named if path.exists()), first, end_us)
    (home / "logs.json").write_text(json.dumps(window, indent=1) + "\n", encoding="utf-8")
    return window


def write_case(directory: Path, item: dict[str, Any]) -> None:
    """A case's state and everything else about it, in the two files a report reads."""
    label = item["case"]["label"]
    state = item.pop("state", None)
    if state is not None:
        (directory / "states" / f"{label}.json").write_text(
            json.dumps(state, ensure_ascii=False) + "\n", encoding="utf-8"
        )
    (directory / "cases" / f"{label}.json").write_text(
        json.dumps(item, indent=1, sort_keys=True, default=str, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )


def run(
    tag: str,
    api: Orrery,
    budget: Budget,
    scenarios: tuple[str, ...],
    models: tuple[str, ...],
    repeats: int,
    revision: str,
) -> dict[str, Any]:
    """Every twin, then every real run. A guard stop keeps what exists and is reported."""
    directory = COMPARE / tag
    directory.mkdir(parents=True, exist_ok=True)
    cases: list[dict[str, Any]] = []
    stopped: list[str] = []
    for name in scenarios:
        for twin in TWINS:
            cases.append(send_twin(api, SCENARIOS[name], twin, directory, revision))
    for name in scenarios:
        for model in models:
            for repeat in range(1, repeats + 1):
                try:
                    cases += real_cases(api, budget, SCENARIOS[name], model, repeat, tag)
                except (BudgetStop, RunRejected) as error:
                    stopped.append(f"{name}/{model}/{repeat}: {error}")
    settle(api, cases)
    replay_check(api, cases)
    log_check(cases, stack.DIRECTORY / "server.log")
    (directory / "cases").mkdir(exist_ok=True)
    (directory / "states").mkdir(exist_ok=True)
    for item in cases:
        write_case(directory, item)
    index = {
        "tag": tag,
        "revision": revision,
        "finished": iso(time.time_ns() // 1000),
        "scenarios": list(scenarios),
        "models": list(models),
        "repeats": repeats,
        "cases": sorted(item["case"]["label"] for item in cases),
        "stopped": stopped,
        "budget": budget.summary(),
    }
    (directory / "index.json").write_text(json.dumps(index, indent=1) + "\n", encoding="utf-8")
    return index
