"""Commands for real traffic. Every model call goes through the budget ledger."""

import argparse
import dataclasses
import json
import subprocess
import sys
import time
from typing import Any

from . import (
    campaign,
    corpus,
    evaluation,
    frameworks,
    matrix,
    pipeline,
    rejudge,
    reverify,
    scrub,
    stack,
    tally,
    transcript,
    versus,
)
from . import report as comparison_report
from .budget import HAIKU, LUNA, PROVIDERS, ROOT, STATE, TERRA, Budget, BudgetStop
from .orrery_api import Orrery
from .scenario import SCENARIOS
from .transcript import RunRejected


def _print(value: Any) -> None:
    print(json.dumps(value, indent=1, sort_keys=True, default=str))


def _pilot(api: Orrery, budget: Budget, tag: str, scenario: str) -> int:
    """One real run per model. A guard stop keeps what exists and is reported, not retried."""
    summaries = []
    for model in (HAIKU, LUNA, TERRA):
        run_id = f"pilot-{tag}-{scenario}-{model}"
        try:
            summaries.append(pipeline.run_once(model, SCENARIOS[scenario], run_id, api, budget))
        except (BudgetStop, RunRejected) as error:
            summaries.append({"run_id": run_id, "model": model, "stopped": str(error)})
    path = STATE / f"pilot-{tag}-{scenario}.json"
    path.write_text(json.dumps(summaries, indent=1, default=str) + "\n", encoding="utf-8")
    _print({"pilot": str(path), "runs": [row.get("run_id") for row in summaries]})
    return 0 if all("stopped" not in row for row in summaries) else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("up", help="start the orrery-w8 stack")
    sub.add_parser("down", help="stop the orrery-w8 stack and delete its volumes")
    sub.add_parser("leak-scan", help="find this machine's real run ids in committed files")
    sub.add_parser("budget", help="print the ledger summary")
    opening = sub.add_parser("budget-open", help="start a ledger that is gone, on your word")
    opening.add_argument("--haiku-used", type=int, required=True, help="what the lost one spent")
    opening.add_argument("--credit-baseline", required=True, help="its first credits.balance")
    run = sub.add_parser("run", help="one real run through every channel")
    run.add_argument("--model", required=True, choices=sorted(PROVIDERS))
    run.add_argument("--scenario", default="fix-calc", choices=sorted(SCENARIOS))
    run.add_argument("--run-id")
    pilot = sub.add_parser("pilot", help="one real run per model")
    pilot.add_argument("--tag", default=time.strftime("%Y%m%dT%H%M%S"))
    pilot.add_argument("--scenario", default="fix-calc", choices=sorted(SCENARIOS))
    evaluate = sub.add_parser("evaluate", help="the evaluator path through the chat bridge")
    evaluate.add_argument("--tag", default=time.strftime("%Y%m%dT%H%M%S"))
    apps = sub.add_parser("frameworks", help="the lab's apps through the chat bridge")
    apps.add_argument("--tag", default=time.strftime("%Y%m%dT%H%M%S"))
    apps.add_argument("--apps", default=",".join(frameworks.APPS))
    apps.add_argument("--models", default=",".join((HAIKU, LUNA, TERRA)))
    compare = sub.add_parser("compare", help="mock twins and real runs through one stack")
    compare.add_argument("--tag", default=time.strftime("%Y%m%dT%H%M%S"))
    compare.add_argument("--scenarios", default=",".join(sorted(SCENARIOS)))
    compare.add_argument("--models", default=",".join(matrix.MODELS))
    compare.add_argument("--repeats", type=int, default=2)
    field = sub.add_parser("campaign", help="every scenario on every model, on a running stack")
    field.add_argument("--tag", default="campaign")
    field.add_argument("--scenarios", default=",".join(SCENARIOS))
    field.add_argument("--models", default=",".join(matrix.MODELS))
    field.add_argument("--repeats", type=int, default=2)
    field.add_argument("--capture-only", action="store_true", help="leave the stack for later")
    again = sub.add_parser("campaign-reverify", help="a campaign's bytes on today's product")
    again.add_argument("--from", dest="source", required=True, help="the campaign to resend")
    again.add_argument("--tag", required=True, help="what the new evidence is filed under")
    again.add_argument("--scenarios", help="only these, for a trial under a tag of its own")
    against = sub.add_parser("campaign-versus", help="a campaign against its replay, no stack")
    against.add_argument("--from", dest="source", required=True)
    against.add_argument("--tag", required=True)
    again_judged = sub.add_parser("campaign-rejudge", help="stored verdicts again, no stack")
    again_judged.add_argument("--tag", required=True)
    closing = sub.add_parser("campaign-finish", help="jobs, judges, replay and logs of a campaign")
    closing.add_argument("--tag", default="campaign")
    closing.add_argument(
        "--judge",
        action="append",
        default=[],
        metavar="WORKER=JUDGE",
        help="for one campaign, all three models: replaces the default assignment",
    )
    better = sub.add_parser("campaign-improve", help="improved twins on a fresh stack")
    better.add_argument("--tag", default="campaign")
    totals = sub.add_parser("campaign-summary", help="a campaign's numbers, no stack needed")
    totals.add_argument("--tag", default="campaign")
    replay = sub.add_parser("corpus", help="captured wire bytes as a regression suite")
    replay.add_argument("action", choices=("prove", "build", "refresh", "verify"))
    replay.add_argument("--tag", default="final", help="the comparison whose bytes to use")
    replay.add_argument(
        "--detail-limit", type=int, help="runs of a case read in detail, and when the oracle runs"
    )
    page = sub.add_parser("report", help="write target/real-llm/reports/<tag>.html, no stack")
    page.add_argument("--tag", default="final")
    resend = sub.add_parser("resend", help="send a stored run through both SDKs, no model call")
    resend.add_argument("run_id")
    resend.add_argument("--drop-cost", action="store_true", help="let orrery price the run")
    args = parser.parse_args()
    if args.command == "up":
        stack.start()
        return 0
    if args.command == "down":
        stack.stop()
        return 0
    if args.command == "report":
        written = comparison_report.generate(args.tag)
        _print({key: written[key] for key in ("tag", "rows", "by_class", "unclassified")})
        return 1 if written["unclassified"] else 0
    if args.command == "leak-scan":
        return _leak_scan()
    if args.command == "campaign-rejudge":
        _print(rejudge.run(args.tag))
        return 0
    if args.command == "campaign-versus":
        result = versus.compare(args.source, args.tag)
        path = versus.write(result)
        _print({"written": str(path), **result["totals"]})
        return 1 if versus.UNEXPLAINED in result["totals"]["by_cause"] else 0
    budget = Budget()
    if args.command == "campaign-summary":
        _print(tally.summarize(args.tag, budget))
        return 0
    if args.command == "budget":
        _print(budget.summary())
        return 0
    if args.command == "budget-open":
        budget.open_ledger(args.haiku_used, args.credit_baseline)
        _print(budget.summary())
        return 0
    if args.command == "frameworks":
        report = frameworks.run(
            args.tag, budget, tuple(args.apps.split(",")), tuple(args.models.split(","))
        )
        _print({key: report[key] for key in ("tag", "by_status", "cli_versions", "budget")})
        return 0 if "failed" not in report["by_status"] else 1
    api = Orrery(stack.ENDPOINT)
    try:
        if args.command == "pilot":
            return _pilot(api, budget, args.tag, args.scenario)
        if args.command == "evaluate":
            return _evaluate(api, budget, args.tag)
        if args.command == "resend":
            return _resend(api, args.run_id, args.drop_cost)
        if args.command == "corpus":
            return _corpus(api, args.action, args.tag, args.detail_limit)
        if args.command == "campaign":
            found = campaign.run(
                args.tag,
                api,
                budget,
                tuple(args.scenarios.split(",")),
                tuple(args.models.split(",")),
                args.repeats,
            )
            _print({key: found[key] for key in ("tag", "jobs", "stopped")})
            if not args.capture_only:
                campaign.finish(args.tag, api, budget)
                _print(tally.summarize(args.tag, budget))
            return 1 if found["stopped"] else 0
        if args.command == "campaign-reverify":
            only = tuple(args.scenarios.split(",")) if args.scenarios else None
            replayed = reverify.run(args.source, args.tag, api, budget, only)
            _print({key: replayed[key] for key in ("tag", "jobs", "stopped", "wire_changes")})
            return 1 if replayed["wire_changes"] else 0
        if args.command == "campaign-improve":
            stack.fresh()
            _print(campaign.improve(args.tag, api))
            return 0
        if args.command == "campaign-finish":
            judges = campaign.judges_of(args.judge) if args.judge else None
            ended = campaign.finish(args.tag, api, budget, judges)
            _print({key: ended[key] for key in ("tag", "settled", "judged", "replayed")})
            return 0
        if args.command == "compare":
            index = matrix.run(
                args.tag,
                api,
                budget,
                tuple(args.scenarios.split(",")),
                tuple(filter(None, args.models.split(","))),
                args.repeats,
                pipeline.revision(),
            )
            _print({key: index[key] for key in ("tag", "stopped", "budget")})
            return 1 if index["stopped"] else 0
        run_id = args.run_id or f"{args.scenario}-{args.model}-{time.strftime('%Y%m%dT%H%M%S')}"
        _print(pipeline.run_once(args.model, SCENARIOS[args.scenario], run_id, api, budget))
        return 0
    except (BudgetStop, RunRejected) as error:
        print(f"stopped: {error}", file=sys.stderr)
        return 1
    finally:
        api.close()


def _leak_scan() -> int:
    """Files are named and ids are not: this runs where a log may be read by anyone."""
    tracked = subprocess.run(
        ["git", "ls-files", "-z"], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout
    ids = scrub.run_ids(STATE / "runs")
    found = scrub.holding((ROOT / name for name in tracked.split("\0") if name), ids)
    _print({"real_run_ids": len(ids), "files_holding_one": found})
    return 1 if found else 0


def _corpus(api: Orrery, action: str, tag: str, detail_limit: int | None) -> int:
    """Each action starts from an empty stack: that is what makes a replay a proof."""
    stack.fresh({"ORRERY_INGEST_MAX_START_AGE_DAYS": stack.CORPUS_AGE_DAYS})
    if action == "prove":
        result = corpus.prove(api, tag, pipeline.revision(), detail_limit=detail_limit)
        _print({key: value for key, value in result.items() if key != "rows"})
        return 0 if result["same_reads"] == result["same_bytes"] == result["cases"] else 1
    if action == "build":
        _print(corpus.build(api, tag))
        return 0
    if action == "refresh":
        _print(corpus.refresh(api))
        return 0
    outcome = corpus.verify(api)
    _print(outcome)
    return 0 if outcome["matching"] == outcome["fixtures"] else 1


def _evaluate(api: Orrery, budget: Budget, tag: str) -> int:
    """The report is written whatever happens. Failed checks are its findings."""
    report = evaluation.run(tag, api, budget)
    _print({key: report[key] for key in ("tag", "checks", "bridge", "budget")})
    return 1 if report["checks"]["failed"] else 0


def _resend(api: Orrery, run_id: str, drop_cost: bool) -> int:
    """Rerun the adapters and the checks on stored evidence, in a new directory."""
    source = STATE / "runs" / run_id
    run = transcript.from_json(json.loads((source / "record.json").read_text(encoding="utf-8")))
    facts = json.loads((source / "ground-truth.json").read_text(encoding="utf-8"))
    if drop_cost:
        run = dataclasses.replace(run, cost_usd=None)
        facts["cost_usd"] = None
    workspace = api.workspace("reality-resend")
    projects = {name: name for name in ("langsmith", "otel")}
    for name in ("langsmith", "otel"):
        projects[name + "_id"] = api.project(workspace, name)
    directory = source / f"resend-{time.strftime('%Y%m%dT%H%M%S')}"
    directory.mkdir()
    result = pipeline.channels(run, facts, directory, api, workspace, projects, None, None, run_id)
    _print(result)
    return 0
