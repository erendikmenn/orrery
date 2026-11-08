"""A finished campaign's real traffic again, on today's product, at no model cost.

No model runs here. Every job's recorded bytes go through the recording proxy into a
stack of its own tag, channel by channel, in the order and the metric windows the
campaign captured them in. The oracle then predicts from the new ledger, because that is
what was really sent, and `campaign.verify` reads the result exactly as it reads a live job.

One thing changes on the wire: the workspace header, because a stack makes its own
workspaces. Project ids stay, through `POST /langsmith/sessions` with the recorded id, so
no body has to be touched: OTLP spans name their project. `corpus.wire_changes` holds every
other part of every send to the source ledger, and any difference is a failure.

The source is evidence: it is read and never written. Ground truth and records are copied,
since a replay learns nothing new about what the model did.
"""

import json
import shutil
import subprocess
import time
import traceback
from concurrent.futures import Future, ProcessPoolExecutor
from dataclasses import asdict
from multiprocessing import get_context
from pathlib import Path
from typing import Any

import httpx
from orrery_oracle_live.normalize import iso

from . import campaign, corpus, pipeline, recorder, stack
from .budget import ROOT, Budget
from .campaign import Job
from .matrix import COMPARE
from .orrery_api import Orrery
from .predict import metric_counts
from .stack import ENDPOINT
from .tally import run_directories

CARRIED = ("cli_version", "facts", "emitted", "family", "native_parent")
EVIDENCE = ("record*.json", "ground-truth*.json")
# The CLI's own export happens while the agent works, and the SDKs send the finished run.
SEND_ORDER = ("native", *campaign.SDK_CHANNELS)
# Every Codex export is about 57 roots, so a whole campaign is thousands of evaluator jobs.
WORKER_CONCURRENCY = "8"


def sources(tag: str) -> list[tuple[Path, dict[str, Any]]]:
    """Every job of a campaign in the order it was captured."""
    found = [
        (directory, json.loads((directory / "capture.json").read_text(encoding="utf-8")))
        for directory in run_directories(tag)
    ]
    return sorted(found, key=lambda pair: int(pair[1]["started_us"]))


def product_tree() -> str:
    """The commit a campaign's revision names can move on; what the server is built from can't."""
    done = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD:crates"], cwd=ROOT, capture_output=True, text=True
    )
    return done.stdout.strip()


def provision(api: Orrery, projects: dict[str, str]) -> str:
    """A workspace of its own, as the campaign gave a job, with the projects its bytes name."""
    workspace = api.workspace("real")
    for channel in pipeline.CHANNELS:
        api.session(workspace, projects[channel + "_id"], channel)
    return workspace


def resend(source: Path, state: dict[str, Any], tag: str, api: Orrery) -> dict[str, Any]:
    """One job's channels in the order they went out, each in its own metric window."""
    recorded = state["job"]
    job = Job(tag, recorded["scenario"], recorded["model"], recorded["repeat"])
    shutil.rmtree(job.directory, ignore_errors=True)
    job.directory.mkdir(parents=True)
    fresh: dict[str, Any] = {
        "job": asdict(job),
        "workspace": None,
        "projects": state["projects"],
        "revision": pipeline.revision(),
        "windows": {},
        "started_us": time.time_ns() // 1000,
        "replay_of": {
            "tag": recorded["tag"],
            "run": source.name,
            "workspace": state["workspace"],
            "revision": state["revision"],
            "started_us": state["started_us"],
        },
    }
    if "stopped" in state:
        fresh["stopped"] = state["stopped"]
        (job.directory / "capture.json").write_text(json.dumps(fresh, indent=1) + "\n")
        return fresh
    for pattern in EVIDENCE:
        for path in source.glob(pattern):
            shutil.copy2(path, job.directory / path.name)
    fresh.update({key: state[key] for key in CARRIED if key in state})
    workspace = provision(api, state["projects"])
    fresh["workspace"] = workspace
    label = f"{job.scenario}/{job.model}"
    changes: list[str] = []
    for channel in SEND_ORDER:
        origin = source / f"ledger-{channel}.jsonl"
        ledger = job.directory / f"ledger-{channel}.jsonl"
        wires = corpus.recorded(origin) if origin.exists() and origin.stat().st_size else []
        before = metric_counts()
        if wires:
            with recorder.recording(ENDPOINT, ledger, label, workspace) as (url, _):
                corpus.send(url, wires, workspace)
        else:
            ledger.touch()
        fresh["windows"][channel] = [before, metric_counts()]
        changes += [f"{channel} {line}" for line in corpus.wire_changes(origin, ledger, workspace)]
    fresh["wire_changes"] = changes
    fresh["finished_us"] = time.time_ns() // 1000
    (job.directory / "capture.json").write_text(
        json.dumps(fresh, indent=1, default=str) + "\n", encoding="utf-8"
    )
    return fresh


def alive(api: Orrery, state: dict[str, Any]) -> bool:
    """Whether this stack still holds a job's workspace: a lost stack lost the job too."""
    if state["workspace"] is None:
        return True
    try:
        return api.client.get(f"/api/v1/workspaces/{state['workspace']}").status_code == 200
    except httpx.HTTPError:
        return False


def prepare(home: Path) -> None:
    """An empty stack the first time. Later the same one, or a server on what it left."""
    settings = {
        "ORRERY_INGEST_MAX_START_AGE_DAYS": stack.CORPUS_AGE_DAYS,
        "ORRERY_WORKER_CONCURRENCY": WORKER_CONCURRENCY,
    }
    begun = home / "stack-begun.json"
    if begun.exists():
        stack.resume(settings)
        return
    stack.fresh(settings)
    begun.write_text(json.dumps({"at": iso(time.time_ns() // 1000)}) + "\n", encoding="utf-8")


def run(
    source: str,
    tag: str,
    api: Orrery,
    budget: Budget,
    scenarios: tuple[str, ...] | None = None,
) -> dict[str, Any]:
    """Twins, then every job, with verification beside it. Done work is skipped on a rerun."""
    if source == tag:
        raise ValueError("a replay never writes over the campaign it resends")
    found = sources(source)
    if scenarios is not None:
        found = [pair for pair in found if pair[1]["job"]["scenario"] in scenarios]
    if not found:
        raise ValueError(f"campaign {source} has no such jobs")
    home = COMPARE / tag
    home.mkdir(parents=True, exist_ok=True)
    prepare(home)
    names = tuple(dict.fromkeys(state["job"]["scenario"] for _, state in found))
    campaign.send_twins(home, api, names)
    log = home / "campaign.log"
    pending: list[tuple[Job, Future[list[str]]]] = []
    stopped: list[str] = []
    changed: dict[str, list[str]] = {}
    with ProcessPoolExecutor(
        max_workers=campaign.VERIFIERS, mp_context=get_context("spawn")
    ) as pool:
        for directory, state in found:
            recorded = state["job"]
            job = Job(tag, recorded["scenario"], recorded["model"], recorded["repeat"])
            done = job.directory / "capture.json"
            fresh = json.loads(done.read_text(encoding="utf-8")) if done.exists() else None
            if fresh is None or not alive(api, fresh):
                (job.directory / "verified.json").unlink(missing_ok=True)
                try:
                    fresh = resend(directory, state, tag, api)
                except Exception:
                    job.directory.mkdir(parents=True, exist_ok=True)
                    (job.directory / "capture-error.txt").write_text(traceback.format_exc())
                    stopped.append(f"{job.run_id}: replay error")
                    campaign._log(log, job.run_id, "replay error")
                    continue
                campaign._log(log, job.run_id, fresh.get("stopped") or "replayed")
            if fresh.get("wire_changes"):
                changed[job.run_id] = fresh["wire_changes"]
            if "stopped" in fresh:
                stopped.append(f"{job.run_id}: {fresh['stopped']}")
            elif not (job.directory / "verified.json").exists():
                future = pool.submit(campaign.safe_verify, tag, str(job.directory))
                pending.append((job, future))
        for job, future in pending:
            try:
                future.result()
                campaign._log(log, job.run_id, "verified")
            except Exception as error:
                stopped.append(f"{job.run_id}: verify {type(error).__name__}: {error}")
                campaign._log(log, job.run_id, f"verify failed: {type(error).__name__}")
    states = [state["job"] for _, state in found]
    index = {
        "tag": tag,
        "replay_of": source,
        "source_revisions": sorted({state["revision"] for _, state in found}),
        "product_tree": product_tree(),
        "revision": pipeline.revision(),
        "finished_capture": iso(time.time_ns() // 1000),
        "scenarios": list(names),
        "models": list(dict.fromkeys(job["model"] for job in states)),
        "repeats": max(job["repeat"] for job in states),
        "jobs": len(found),
        "stopped": stopped,
        "wire_changes": changed,
        "budget": budget.summary(),
    }
    (home / "capture-index.json").write_text(json.dumps(index, indent=1) + "\n", encoding="utf-8")
    return index
