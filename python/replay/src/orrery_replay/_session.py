"""One replay: what happens at each step the agent takes."""

from __future__ import annotations

import inspect
import json
import shlex
import sys
import threading
import weakref
from collections.abc import Callable, Collection
from dataclasses import dataclass, field
from typing import Any, Literal

import langsmith
from langsmith.run_trees import RunTree

from . import _values
from ._errors import CannotGiveBack, RecordedError, Stopped
from ._record import Place, Recording, Step, refuse

Mark = Literal["recorded", "edited", "ran", "stopped"]

MARK = "orrery_replay"
REASON = "orrery_replay_reason"
MATCH = "orrery_replay_match"
REPLAY_ID = "orrery_replay_id"
REPLAY_OF = "orrery_replay_of"
_OWN = (MARK, REASON, MATCH, REPLAY_ID, REPLAY_OF)
# orrery cuts a metadata value at 1,024 bytes.
_REASON_LENGTH = 240
# How much of a call the terminal shows before asking for a yes.
_ASKED = 4000

_UNMATCHED = "unmatched"


@dataclass(eq=False)
class Traced:
    """One function under ``@traceable``."""

    fn: Callable[..., Any]
    name: str
    kind: str
    process_inputs: Callable[[dict[str, Any]], dict[str, Any]] | None
    shapes_outputs: bool
    # It answers piece by piece: a generator, or a call with a `reduce_fn`.
    streams: bool
    # The SDK leaves such a call's step open when no `Exception` ends it.
    left_open: bool
    # Plans of calls that have not started yet, for the one SDK path that runs a
    # function outside its step's context (an async call with a stream).
    waiting: list[Plan] = field(default_factory=list)


@dataclass(eq=False)
class Plan:
    """What is to happen at one step."""

    mark: Mark
    reason: str | None = None
    # An answered step: its value or its failure, and what the new trace shows.
    answered: bool = False
    value: Any = None
    failure: RecordedError | None = None
    shown: dict[str, Any] | None = None
    # A step that runs with other arguments than the agent gave.
    changed: dict[str, Any] | None = None
    by_order: bool = False
    tree: RunTree | None = None
    given: str = ""
    entered: bool = False


# Every function under `@traceable`, to check the answers before anything runs.
functions: weakref.WeakSet[Traced] = weakref.WeakSet()


class Session:
    """The state of a replay. Steps may arrive from several threads."""

    def __init__(
        self,
        recording: Recording,
        client: langsmith.Client,
        allow: Collection[str] = (),
        by_order: bool = False,
        ask: Callable[[str, str, Any], bool] | None = None,
    ) -> None:
        self.recording = recording
        self.client = client
        self.allow = frozenset(allow)
        self.by_order = by_order
        self.ask = ask or ask_in_terminal
        self.reached = False
        self.stopped: Stopped | None = None
        self.trace_ids: list[str] = []
        self._marks: dict[str, tuple[str, Mark]] = {}
        self._lock = threading.RLock()
        self._used: set[str] = set()
        self._matched: dict[str, str] = {}
        self._plans: dict[str, Plan] = {}

    @property
    def steps(self) -> list[tuple[str, Mark]]:
        """Name and mark of every step so far, in the order they began."""
        return list(self._marks.values())

    def check_functions(self) -> None:
        """Refuses when a function that is loaded cannot return its recorded answer."""
        known = list(functions)
        needed = [(step, step.outputs, step.error) for step in self.recording.needed()]
        if self.recording.outputs is not None:
            needed.append((self.recording.edited, self.recording.outputs, None))
        problems = []
        for step, outputs, error in needed:
            why = None
            for traced in known:
                if (traced.name, traced.kind) != (step.name, step.kind):
                    continue
                try:
                    self._answer("recorded", traced, step.inputs, outputs, error)
                    why = None
                    break
                except CannotGiveBack as cannot:
                    why = cannot
            if why is not None:
                problems.append(f"{step.shown}: {why}")
        refuse(problems)

    # -- Steps -------------------------------------------------------------

    def check_running(self) -> None:
        if self.stopped is not None:
            raise self.stopped

    def open(self, tree: RunTree, traced: Traced | None) -> None:
        """A step is about to begin: decides what happens, before the SDK sends it."""
        # Whatever the agent's code says, a replay writes to its own project.
        tree.ls_client = self.client
        tree.replicas = []
        if tree.parent_run_id is None:
            tree.session_name = self.recording.project
        with self._lock:
            self.check_running()
            tree.inputs = tree.inputs or {}
            given = _values.key(_values.as_json(tree.inputs))
            plan = self._plan(tree, traced, given)
            plan.tree, plan.given = tree, given
            self._plans[str(tree.id)] = plan
            if traced is not None:
                traced.waiting.append(plan)
            if plan.changed is not None:
                tree.inputs = {**tree.inputs, **plan.changed}
            self._sign(tree, plan)
            if plan.mark == "stopped":
                self.stopped = Stopped(tree.name, plan.reason or "")
        if traced is None:
            # Nothing of ours surrounds this step's code, so it ends here.
            tree.end()
            tree.post()
            self.check_running()

    def enter(
        self, traced: Traced, tree: RunTree | None, args: tuple[Any, ...], kwargs: dict[str, Any]
    ) -> Plan:
        """The code of a step is next: its plan, or ``Stopped``."""
        with self._lock:
            plan = self._plan_of(traced, tree, args, kwargs)
            if plan is None:
                # The agent turned tracing off for this one: no step, no record.
                self.check_running()
                self._unseen(traced, args, kwargs)
                return Plan("ran")
            plan.entered = True
            traced.waiting.remove(plan)
            if self.stopped is not None:
                self._end_stream(traced, plan)
                raise self.stopped
            return plan

    def halt(self, traced: Traced, plan: Plan, reason: str) -> Stopped:
        """Stops at a step that had begun, before its code ran."""
        with self._lock:
            assert plan.tree is not None
            plan.mark, plan.reason = "stopped", reason
            self._sign(plan.tree, plan)
            self.stopped = self.stopped or Stopped(plan.tree.name, reason)
            self._end_stream(traced, plan)
            return self.stopped

    def closing(self, tree: RunTree) -> Plan | None:
        """The plan of a step that ends, when the trace answered it."""
        plan = self._plans.get(str(tree.id))
        return plan if plan is not None and plan.answered else None

    # -- Deciding ----------------------------------------------------------

    def _plan(self, tree: RunTree, traced: Traced | None, given: str) -> Plan:
        if traced is None:
            return _stop(
                "its code is out of the replay's reach: it is a `with trace(...)` block, or its "
                "function was decorated before orrery_replay was imported"
            )
        if tree.parent_run_id is None:
            parent: str | None = None
        else:
            parent = self._matched.get(str(tree.parent_run_id), _UNMATCHED)
        here = [
            step
            for step in self.recording.steps
            if step.id not in self._used
            and (step.parent, step.name, step.kind) == (parent, tree.name, tree.run_type)
        ]
        step = next((step for step in here if step.key == given), None)
        by_order = False
        if step is None and self.by_order and not self.reached:
            step = next((step for step in here if step.place is not Place.AFTER), None)
            by_order = step is not None
        if step is not None:
            self._used.add(step.id)
            self._matched[str(tree.id)] = step.id
        elif not self.reached:
            return _stop(self._divergence(tree, here))
        if step is None or step.place is Place.AFTER:
            plan = self._after(tree, traced, step, given)
        elif step.place is Place.HOLDS:
            plan = Plan("ran")
        elif step.place is Place.BEFORE:
            plan = self._give_back("recorded", traced, step.inputs, step.outputs, step.error)
        else:
            self.reached = True
            plan = self._edited(tree, traced, step)
        plan.by_order = by_order
        return plan

    def _edited(self, tree: RunTree, traced: Traced, step: Step) -> Plan:
        if self.recording.outputs is not None:
            return self._give_back("edited", traced, step.inputs, self.recording.outputs, None)
        edit = _values.changed(step.inputs, self.recording.inputs or {})
        if traced.process_inputs and not _values.is_openai_chat(traced.fn):
            return _stop("its inputs are reshaped by process_inputs, so an edit has no way back")
        # Other arguments than the recorded ones: nothing in the trace answers them.
        if tree.run_type != "llm" and not self._may_run(tree, {**step.inputs, **edit}):
            return _stop(_needs_yes(tree.name))
        return Plan("edited", changed=edit)

    def _after(self, tree: RunTree, traced: Traced, step: Step | None, given: str) -> Plan:
        if (
            tree.run_type == "llm"
            or tree.name in self.allow
            or (
                tree.run_type == "chain"
                and self.recording.holds_others(tree.name, str(tree.run_type))
            )
        ):
            return Plan("ran")
        equal = step or next(
            (
                step
                for step in self.recording.steps
                if step.id not in self._used
                and step.place in (Place.BEFORE, Place.AFTER)
                and (step.name, step.kind, step.key) == (tree.name, tree.run_type, given)
            ),
            None,
        )
        if equal is not None:
            plan = self._give_back("recorded", traced, equal.inputs, equal.outputs, equal.error)
            if plan.mark != "stopped":
                self._used.add(equal.id)
                self._matched[str(tree.id)] = equal.id
                return plan
        if self.ask(tree.name, str(tree.run_type), _values.as_json(tree.inputs)):
            return Plan("ran")
        return _stop(_needs_yes(tree.name))

    def _may_run(self, tree: RunTree, inputs: dict[str, Any]) -> bool:
        return tree.name in self.allow or self.ask(tree.name, str(tree.run_type), inputs)

    def _give_back(
        self,
        mark: Mark,
        traced: Traced,
        inputs: dict[str, Any],
        outputs: dict[str, Any] | None,
        error: str | None,
    ) -> Plan:
        try:
            return self._answer(mark, traced, inputs, outputs, error)
        except CannotGiveBack as cannot:
            return _stop(f"its answer cannot be given back: {cannot}")

    @staticmethod
    def _answer(
        mark: Mark,
        traced: Traced,
        inputs: dict[str, Any],
        outputs: dict[str, Any] | None,
        error: str | None,
    ) -> Plan:
        if traced.streams:
            raise CannotGiveBack("it answers piece by piece")
        if error:
            return Plan(mark, answered=True, failure=RecordedError(error))
        if outputs is None:
            raise CannotGiveBack("the trace has none")
        chat = _values.is_openai_chat(traced.fn)
        if chat and "X-Stainless-Raw-Response" in (inputs.get("extra_headers") or {}):
            raise CannotGiveBack("the agent reads the raw HTTP response")
        if traced.shapes_outputs and not chat:
            raise CannotGiveBack("the trace holds a reshaped copy of it (process_outputs)")
        value = _values.chat_completion(outputs) if chat else _values.answer(traced.fn, outputs)
        return Plan(mark, answered=True, value=value, shown=_values.without_usage(outputs))

    def _divergence(self, tree: RunTree, here: list[Step]) -> str:
        """Why a step before the edited one matches nothing."""
        nearest = next((step for step in here if step.place is not Place.AFTER), None)
        if nearest is None:
            where = "at this point" if tree.parent_run_id else "as the start of the agent"
            return f"the agent no longer does what was recorded: the trace has no such step {where}"
        found = _values.difference(nearest.inputs, _values.as_json(tree.inputs))
        return f"the agent no longer does what was recorded: {found}"

    def _plan_of(
        self, traced: Traced, tree: RunTree | None, args: tuple[Any, ...], kwargs: dict[str, Any]
    ) -> Plan | None:
        plan = self._plans.get(str(tree.id)) if tree is not None else None
        if plan is not None and not plan.entered and plan in traced.waiting:
            return plan
        # An async call with a stream runs in its caller's context, so its step is
        # found by its inputs. Equal calls are interchangeable.
        if not traced.left_open or not traced.waiting:
            return None
        inputs = _arguments(traced.fn, args, kwargs)
        if traced.process_inputs:
            inputs = traced.process_inputs(inputs)
        given = _values.key(_values.as_json(inputs))
        return next((p for p in traced.waiting if p.given == given), None)

    def _unseen(self, traced: Traced, args: tuple[Any, ...], kwargs: dict[str, Any]) -> None:
        inputs = _values.as_json(_arguments(traced.fn, args, kwargs))
        if traced.name in self.allow or self.ask(traced.name, traced.kind, inputs):
            self._marks[f"unseen {len(self._marks)}"] = (traced.name, "ran")
            return
        self.stopped = Stopped(
            traced.name, f"tracing is turned off for it, and {_needs_yes(traced.name)}"
        )
        raise self.stopped

    # -- The new trace -----------------------------------------------------

    def _sign(self, tree: RunTree, plan: Plan) -> None:
        metadata = tree.extra.setdefault("metadata", {})
        # A step starts with a copy of its parent's metadata, signature included.
        for name in _OWN:
            metadata.pop(name, None)
        metadata[MARK] = plan.mark
        if plan.reason:
            metadata[REASON] = plan.reason[:_REASON_LENGTH]
        if plan.by_order:
            metadata[MATCH] = "order"
        if tree.parent_run_id is None:
            metadata[REPLAY_ID] = self.recording.replay_id
            metadata[REPLAY_OF] = self.recording.trace_id
            if str(tree.id) not in self.trace_ids:
                self.trace_ids.append(str(tree.id))
        self._marks[str(tree.id)] = (tree.name, plan.mark)

    @staticmethod
    def _end_stream(traced: Traced, plan: Plan) -> None:
        if traced.left_open and plan.tree is not None:
            plan.tree.end()
            plan.tree.patch()


def _stop(reason: str) -> Plan:
    return Plan("stopped", reason=reason)


def _needs_yes(name: str) -> str:
    return f"it would run again, and nobody allowed it (--allow {shlex.quote(name)})"


def _arguments(
    fn: Callable[..., Any], args: tuple[Any, ...], kwargs: dict[str, Any]
) -> dict[str, Any]:
    call = inspect.signature(fn).bind_partial(*args, **kwargs)
    call.apply_defaults()
    found = {name: value for name, value in call.arguments.items() if name not in ("self", "cls")}
    for parameter in inspect.signature(fn).parameters.values():
        if parameter.kind is parameter.VAR_KEYWORD:
            found.update(found.pop(parameter.name, {}))
    return found


def ask_in_terminal(name: str, kind: str, inputs: Any) -> bool:
    """Shows a call and asks whether it may run. Without a terminal, no."""
    if not (sys.stdin and sys.stdin.isatty() and sys.stderr.isatty()):
        return False
    call = _values.printable(json.dumps(inputs, indent=2, ensure_ascii=False))
    if len(call) > _ASKED:
        call = f"{call[:_ASKED]}\n… and {len(call) - _ASKED} more characters"
    print(f"\n{_values.printable(name)} ({kind}) wants to run with:\n{call}", file=sys.stderr)
    print("Run it? [y/N] ", end="", file=sys.stderr, flush=True)
    return sys.stdin.readline().strip().lower() in ("y", "yes")
