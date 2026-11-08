"""The campaign in numbers: every figure of the report's tables, from artifacts only."""

import json
import re
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

from . import difference, findings, transcript, truth
from .budget import HAIKU, LUNA, STATE, TERRA, Budget
from .matrix import COMPARE
from .profile import WORST_FIRST
from .scenario import SCENARIOS

LAYERS = tuple(f"L{index}" for index in range(16))
PROBED = {"L11", "L12", "L14", "L15"}
# A channel, the twin frozen before any comparison, and which shape stands for which models.
TWIN_SHAPES = (
    (
        "langsmith",
        "e2e-langsmith",
        (
            ((HAIKU,), ("recorded-langsmith",)),
            ((LUNA, TERRA), ("recorded-langsmith", "recorded-codex-langsmith")),
        ),
    ),
    (
        "otel",
        "e2e-otlp",
        (
            ((HAIKU,), ("recorded-otlp",)),
            ((LUNA, TERRA), ("recorded-otlp", "recorded-codex-otlp")),
        ),
    ),
)


def probe_status(layer: str, item: dict[str, Any]) -> str:
    """The layers the oracle leaves unchecked on real traffic, from the campaign's own probes."""
    layers = item["layers"]
    probe = {"L11": "jobs", "L12": "jobs", "L14": "replay", "L15": "logs"}[layer]
    if probe not in layers.get(layer, {}):
        return "did not run"
    if layer == "L11":
        jobs = layers["L11"]["jobs"]
        whole = jobs["created"] >= item.get("closed_roots", jobs["roots_on_the_wire"])
        return "pass" if whole and set(jobs["by_status"]) <= {"succeeded"} else "fail"
    if layer == "L12":
        return (
            "pass"
            if layers["L12"]["jobs"]["feedback_rows"] == layers["L11"]["jobs"]["created"]
            else "fail"
        )
    if layer == "L14":
        return "pass" if layers["L14"]["replay"]["same_reads"] else "fail"
    logs = layers["L15"]["logs"]
    if item.get("log_window_lines") == 0:
        return "unchecked"  # Nothing was written in the window, so nothing could fail.
    clean = not (logs["warnings_and_errors"] or logs["payload_text_in_logs"])
    return "pass" if clean else "fail"


def oracle_status(layer: str, item: dict[str, Any]) -> str:
    counts = item["oracle"]["layers"].get(layer, {})
    return next((name for name in WORST_FIRST if counts.get(name)), "did not run")


def layer_table(cases: list[dict[str, Any]]) -> dict[str, dict[str, dict[str, int]]]:
    """Layer to channel to status counts, one count per case."""
    table: dict[str, dict[str, Counter[str]]] = {layer: defaultdict(Counter) for layer in LAYERS}
    for item in cases:
        if item["case"]["kind"] != "real":
            continue
        for layer in LAYERS:
            read = probe_status if layer in PROBED else oracle_status
            table[layer][item["case"]["channel"]][read(layer, item)] += 1
    return {
        layer: {channel: dict(counts) for channel, counts in channels.items()}
        for layer, channels in table.items()
    }


def outcome_of(scenario: str, outcome: dict[str, Any]) -> list[str]:
    """What a run's outcome counts as. An earlier turn of a session has none to count.

    A scenario with nothing to look for cannot come out wrong, so it says nothing either
    way, whatever the older facts recorded.
    """
    verdict = outcome["as_expected"]
    if outcome.get("not_asserted") or (verdict is not None and not SCENARIOS[scenario].asserts):
        return ["not_asserted"]
    if verdict is None:
        return []
    return ["as_expected" if verdict else "not_as_expected"]


def tool_table(directories: list[Path]) -> dict[str, Any]:
    """Tools as the stored records have them: sub-agents' too, and what each named outside.

    The check runs on the records, so an older run answers to today's check.
    """
    tools: Counter[str] = Counter()
    outside = []
    for directory in directories:
        for path in sorted(directory.glob("record*.json")):
            run = transcript.from_json(json.loads(path.read_text(encoding="utf-8")))
            tools[run.model] += len(run.tool_calls)
            box = truth.box_of(run)
            for tool in run.tool_calls:
                named = truth.paths_outside(tool.arguments, box)
                if named:
                    outside.append(
                        {
                            "run": directory.name,
                            "model": run.model,
                            "tool": tool.name,
                            "paths": len(named),
                            "failed": tool.is_error,
                        }
                    )
    return {"with_sub_agents": dict(tools), "outside_sandbox": outside}


def run_table(states: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    table: dict[str, Counter[str]] = defaultdict(Counter)
    categories: dict[str, Counter[str]] = defaultdict(Counter)
    for state in states:
        model = state["job"]["model"]
        table[model]["jobs"] += 1
        categories[model][SCENARIOS[state["job"]["scenario"]].category] += 1
        if "stopped" in state:
            table[model]["jobs_stopped"] += 1
            continue
        for fact in state["facts"]:
            table[model]["runs"] += 1
            table[model]["model_calls"] += fact["model_calls"]
            table[model]["tool_calls"] += fact["tool_calls"]
            table[model]["tool_errors"] += fact["tool_errors"]
            table[model]["prompt_tokens"] += fact["tokens"]["prompt_tokens"]
            table[model]["cache_read_tokens"] += fact["tokens"]["cache_read_tokens"]
            table[model]["output_tokens"] += fact["tokens"]["output_tokens"]
            table[model]["killed"] += fact.get("stopped") is not None
            table[model]["failed_as_a_whole"] += bool(fact["is_error"])
            table[model]["parser_disagreements"] += len(fact["parser_disagreements"])
            table[model].update(outcome_of(state["job"]["scenario"], fact["outcome"]))
    return {
        model: {**counts, "by_category": dict(sorted(categories[model].items()))}
        for model, counts in table.items()
    }


def truth_table(cases: list[dict[str, Any]]) -> dict[str, dict[str, int]]:
    table: dict[str, Counter[str]] = defaultdict(Counter)
    for item in cases:
        if item["case"]["kind"] == "real" and item["case"]["channel"] != "native":
            channel = item["case"]["channel"]
            table[channel]["facts"] += item.get("ground_truth_facts", 0)
            table[channel]["missed"] += len(item.get("ground_truth_mismatches") or [])
    return {channel: dict(counts) for channel, counts in table.items()}


def judge_table(home: Path) -> dict[str, Any]:
    """Verdicts by judge, against the sandbox where it had something to say.

    Where a scenario asserts nothing, `expected` is only what the scenario declares, so that
    agreement is with a constant, and it is counted apart.
    """
    path = home / "judge.json"
    if not path.exists():
        return {"ran": False}
    rows = json.loads(path.read_text(encoding="utf-8"))
    table: dict[str, Counter[str]] = defaultdict(Counter)
    disagreements = []
    for row in rows:
        counts = table[row["judge"]]
        counts["roots"] += 1
        basis = "sandbox" if SCENARIOS[row["scenario"]].asserts else "scenario"
        if row["verdict"] is None:
            counts["no_verdict"] += 1
        elif row["verdict"] == row.get("expected"):
            counts[f"agree_{basis}"] += 1
        else:
            counts[f"disagree_{basis}"] += 1
            disagreements.append(
                {
                    key: row.get(key)
                    for key in ("scenario", "model", "repeat", "judge", "verdict", "expected")
                }
                | {"basis": basis}
            )
    return {
        "ran": True,
        "by_judge": {judge: dict(counts) for judge, counts in table.items()},
        "disagreements": disagreements,
    }


def twin_table(home: Path) -> list[dict[str, Any]]:
    """What is left of the mock's unrealism, each twin against the models it was shaped from.

    This is in sample: a shape was written after these runs existed, from these runs. It
    shows what a shape answers, and says nothing about traffic it has not seen.
    """
    cases = difference.load(home)
    table = []
    for channel, frozen, shapes in TWIN_SHAPES:
        for models, names in shapes:
            for twin in (frozen, *names):
                rows = difference.rows_of(
                    [
                        item
                        for item in cases
                        if item["case"]["channel"] == channel
                        and item["case"]["source"] in (twin, *models)
                    ]
                )
                found, rest = difference.classify(rows, findings.RULES)
                unreal = [item for item in found if item.klass == difference.MOCK_UNREALISTIC]
                table.append(
                    {
                        "channel": channel,
                        "models": list(models),
                        "twin": twin,
                        "mock_unrealistic": sum(len(item.rows) for item in unreal),
                        "of_which_cost": sum(
                            len(item.rows) for item in unreal if item.title.startswith("Cost")
                        ),
                        "unclassified": len(rest),
                    }
                )
    return table


def run_directories(tag: str) -> list[Path]:
    """This tag's jobs and no other's: a glob for `field` also finds `field-linux`."""
    found = []
    for path in sorted((STATE / "runs").glob(f"compare-{tag}-*/capture.json")):
        if json.loads(path.read_text(encoding="utf-8"))["job"]["tag"] == tag:
            found.append(path.parent)
    return found


def owned(run: str, jobs: set[str], tag: str) -> bool:
    """A reservation of one of these jobs, of an agent or a turn, or of this tag's judges."""
    job = re.sub(r"\.\d+$", "", run.split("/")[0])
    return job in jobs or bool(re.fullmatch(rf"bridge-campaign-{tag}-\d+", run))


def usage(tag: str, budget: Budget, jobs: set[str]) -> dict[str, Any]:
    """Reservations of this campaign, bridged judges included, and the ledger's end state."""
    rows = budget.rows()
    own = [row for row in rows if row["event"] == "reserve" and owned(row["run"], jobs, tag)]
    balances = [row["codex_balance"] for row in rows if row.get("codex_balance") is not None]
    percents = [
        row["codex_used_percent"] for row in rows if row.get("codex_used_percent") is not None
    ]
    return {
        "campaign_cli_runs": dict(Counter(row["model"] for row in own)),
        "ledger": budget.summary(),
        "credit_readings": sorted(set(balances)),
        "used_percent_readings": sorted(set(percents)),
    }


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def summarize(tag: str, budget: Budget | None = None) -> dict[str, Any]:
    home = COMPARE / tag
    guard = budget or Budget()
    cases = [
        json.loads(path.read_text(encoding="utf-8"))
        for path in sorted((home / "cases").glob("*.json"))
    ]
    directories = run_directories(tag)
    states = [
        json.loads((directory / "capture.json").read_text(encoding="utf-8"))
        for directory in directories
    ]
    quiet = sorted(
        directory.name + "/" + path.name.removeprefix("no-traffic-").removesuffix(".txt")
        for directory in directories
        for path in directory.glob("no-traffic-*.txt")
    )
    summary = {
        "tag": tag,
        "scenarios": len({state["job"]["scenario"] for state in states}),
        "cases": Counter(item["case"]["kind"] for item in cases),
        "runs": run_table(states),
        "tools": tool_table(directories),
        "layers": layer_table(cases),
        "logs": read_json(home / "logs.json"),
        "ground_truth": truth_table(cases),
        "judges": judge_table(home),
        "twins": twin_table(home),
        "usage": usage(tag, guard, {directory.name for directory in directories}),
        "stopped": [
            {"job": state["job"], "why": state["stopped"]} for state in states if "stopped" in state
        ],
        "channels_with_no_traffic": quiet,
    }
    (home / "summary.json").write_text(
        json.dumps(summary, indent=1, sort_keys=True, default=str) + "\n", encoding="utf-8"
    )
    return summary
