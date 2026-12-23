"""What orrery holds: the edited step, and the trace it belongs to."""

from __future__ import annotations

import enum
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from typing import Any
from urllib.parse import quote

import httpx
import langsmith

from . import _values
from ._errors import CannotGiveBack, ReplayError

_PAGE = 100
_FIELDS = [
    "id",
    "parent_run_id",
    "name",
    "run_type",
    "inputs",
    "outputs",
    "error",
    "end_time",
    "dotted_order",
    "extra",
]


class Place(enum.Enum):
    """Where a recorded step stands to the edited one."""

    HOLDS = "holds"
    BEFORE = "before"
    EDITED = "edited"
    AFTER = "after"


@dataclass(frozen=True)
class Step:
    """One run of the recorded trace."""

    id: str
    parent: str | None
    name: str
    kind: str
    inputs: dict[str, Any]
    outputs: dict[str, Any] | None
    error: str | None
    ended: bool
    began: str
    source: str | None
    key: str
    place: Place

    @property
    def shown(self) -> str:
        return f"{self.name} ({self.kind})"


@dataclass(frozen=True)
class Recording:
    """A replay and the trace it starts from, its steps in the order they began."""

    replay_id: str
    trace_id: str
    project: str
    steps: tuple[Step, ...]
    edited: Step
    inputs: dict[str, Any] | None
    outputs: dict[str, Any] | None

    @property
    def root(self) -> Step:
        return next(step for step in self.steps if step.id == self.trace_id)

    def needed(self) -> Iterator[Step]:
        """The steps the trace has to answer: begun before the edited one,
        directly under a step whose code runs."""
        holds = {step.id for step in self.steps if step.place is Place.HOLDS}
        for step in self.steps:
            if step.place is Place.BEFORE and step.parent in holds:
                yield step

    def holds_others(self, name: str, kind: str) -> bool:
        """Whether every recorded step of this name and type held other steps."""
        parents = {step.parent for step in self.steps}
        same = [step for step in self.steps if (step.name, step.kind) == (name, kind)]
        return bool(same) and all(step.id in parents for step in same)


def record(replay: dict[str, Any], runs: Iterable[dict[str, Any]]) -> Recording:
    """The recording of a ``Replay`` of the orrery API and the runs of its trace."""
    raw = {run["id"]: run for run in runs}
    edited = raw.get(replay["run_id"])
    if edited is None or replay["trace_id"] not in raw:
        raise ReplayError("The trace of this replay is gone, so there is nothing to answer from.")
    holds = set()
    parent = edited.get("parent_run_id")
    while parent in raw:
        holds.add(parent)
        parent = raw[parent].get("parent_run_id")

    def step(run: dict[str, Any]) -> Step:
        if run["id"] == edited["id"]:
            place = Place.EDITED
        elif run["id"] in holds:
            place = Place.HOLDS
        else:
            place = Place.BEFORE if _began(run) < _began(edited) else Place.AFTER
        inputs = run.get("inputs") or {}
        return Step(
            id=run["id"],
            parent=run.get("parent_run_id"),
            name=run["name"],
            kind=run["run_type"],
            inputs=inputs,
            outputs=run.get("outputs"),
            error=run.get("error"),
            ended=run.get("end_time") is not None,
            began=_began(run),
            source=((run.get("extra") or {}).get("metadata") or {}).get("ls_method"),
            key=_values.key(inputs),
            place=place,
        )

    steps = tuple(sorted(map(step, raw.values()), key=lambda s: s.began))
    if not replay.get("project_name"):
        raise ReplayError(
            "The project this replay writes to was deleted. Edit the step again on the trace page."
        )
    return Recording(
        replay_id=replay["id"],
        trace_id=replay["trace_id"],
        project=replay["project_name"],
        steps=steps,
        edited=next(s for s in steps if s.place is Place.EDITED),
        inputs=replay.get("inputs"),
        outputs=replay.get("outputs"),
    )


def _began(run: dict[str, Any]) -> str:
    """The step's own part of the dotted order: its start time, then its id."""
    return str(run["dotted_order"]).rsplit(".", 1)[-1]


def read(client: langsmith.Client, replay_id: str) -> Recording:
    """Reads the replay and its trace from the orrery ``client`` writes to."""
    langsmith_url = client.api_url.rstrip("/")
    base = langsmith_url.removesuffix("/langsmith")
    if base == langsmith_url:
        raise ReplayError(
            f"LANGSMITH_ENDPOINT is {langsmith_url}, which is not orrery's: "
            "it ends in /langsmith. Set it as the agent that made the trace had it."
        )
    headers = {"x-api-key": client.api_key} if client.api_key else {}
    if workspace := client.workspace_id:
        # Each of orrery's two APIs has its own name for it.
        headers |= {"x-workspace-id": workspace, "x-tenant-id": workspace}
    try:
        with httpx.Client(headers=headers, timeout=60) as http:
            answer = http.get(f"{base}/api/v1/replays/{quote(replay_id, safe='')}")
            if answer.status_code in (400, 404):
                raise ReplayError(f"orrery has no replay {_values.printable(replay_id)}.")
            replay = answer.raise_for_status().json()
            return record(replay, _runs(http, langsmith_url, replay["trace_id"]))
    except httpx.HTTPStatusError as error:
        code = error.response.status_code
        hint = " Check LANGSMITH_API_KEY." if code in (401, 403) else ""
        raise ReplayError(f"orrery answered {code}.{hint}") from error
    except httpx.HTTPError as error:
        raise ReplayError(f"orrery cannot be reached at {base}: {error}") from error


def _runs(http: httpx.Client, url: str, trace_id: str) -> Iterator[dict[str, Any]]:
    body: dict[str, Any] = {"trace": trace_id, "select": _FIELDS, "limit": _PAGE}
    while True:
        page = http.post(f"{url}/runs/query", json=body).raise_for_status().json()
        yield from page["runs"]
        cursor = (page.get("cursors") or {}).get("next")
        if not cursor:
            return
        body["cursor"] = cursor


def check(recording: Recording) -> None:
    """Refuses a trace the helper cannot answer from, naming the steps."""
    problems = []
    for step in recording.steps:
        if step.place in (Place.HOLDS, Place.EDITED) and (why := _foreign(step)):
            problems.append(f"{step.shown} {why}")
    for step in recording.needed():
        if why := _foreign(step) or _unanswerable(step, step.outputs, step.error):
            problems.append(f"{step.shown} {why}")
    if recording.outputs is not None and (
        why := _unanswerable(recording.edited, recording.outputs, None)
    ):
        problems.append(f"{recording.edited.shown} {why}")
    refuse(problems)


def refuse(problems: list[str]) -> None:
    if problems:
        listed = "\n".join(f"  - {_values.printable(problem)}" for problem in problems)
        raise ReplayError(f"This trace cannot be replayed yet:\n{listed}")


def _foreign(step: Step) -> str | None:
    if step.source == "traceable":
        return None
    if step.source == "trace":
        return "was recorded by a `with trace(...)` block, which cannot be answered"
    return "was not recorded by LangSmith's @traceable or wrap_openai"


def _unanswerable(step: Step, outputs: dict[str, Any] | None, error: str | None) -> str | None:
    if error:
        return None
    if outputs is None or (outputs is step.outputs and not step.ended):
        return "has no recorded answer"
    if step.kind != "llm":
        return None
    if step.inputs.get("stream") is True:
        return "answered as a stream, which cannot be given back yet"
    if step.name == "ChatAnthropic":
        return "is an Anthropic call, whose answer cannot be given back yet"
    if outputs.get("object") == "response":
        return "is a call of OpenAI's Responses API, whose answer cannot be given back yet"
    if outputs.get("object") == "chat.completion":
        try:
            _values.chat_completion(outputs)
        except CannotGiveBack as why:
            return f"cannot be given back: {why}"
        except ImportError:
            return "needs the openai package, which is not installed here"
    return None
