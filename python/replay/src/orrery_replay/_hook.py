"""Where the replay meets the SDK: every traced function, and every step it opens.

``traceable`` is wrapped, so a function's code can be answered instead of run.
``RunTree`` is what every step builds, traced by us or not, so nothing begins
unseen. Without a replay both only pass on.
"""

from __future__ import annotations

import functools
import inspect
import threading
from collections.abc import AsyncIterator, Callable, Generator, Iterator
from contextlib import aclosing, contextmanager
from contextvars import ContextVar
from typing import Any

from langsmith import run_helpers
from langsmith.run_trees import RunTree

from . import _values
from ._errors import CannotGiveBack, Stopped
from ._session import Plan, Session, Traced, functions

OVER = "the replay is over"

_active: Session | None = None
# A thread an agent left behind may open steps after its replay ended. It is known
# by the context it copied, or by the trace it was handed.
_within: ContextVar[Session | None] = ContextVar("orrery_replay", default=None)
_over: set[str] = set()
_closed = False
_announced = threading.local()


@contextmanager
def within(session: Session) -> Iterator[None]:
    """The block in which every step of the process belongs to ``session``."""
    global _active
    _active = session
    token = _within.set(session)
    try:
        yield
    finally:
        _within.reset(token)
        _over.update(session.trace_ids)
        _active = None


def _left_behind(trace_id: str | None) -> bool:
    """Whether a step outside a replay comes from one that ended."""
    return _closed or _within.get() is not None or trace_id in _over


def close() -> None:
    """No step begins in this process any more: its only purpose was a replay."""
    global _closed
    _closed = True


def active() -> Session | None:
    return _active


def install() -> None:
    """Wraps the SDK's entry points, once per process."""
    if hasattr(run_helpers.traceable, "__orrery_replay__"):
        return
    real_traceable: Callable[..., Any] = run_helpers.traceable
    real_init = RunTree.__init__
    real_end = RunTree.end

    @functools.wraps(real_traceable)
    def traceable(*args: Any, **kwargs: Any) -> Any:
        if args and callable(args[0]):
            return _wrap(real_traceable, args[0], args[1:], kwargs)
        return lambda fn: _wrap(real_traceable, fn, args, kwargs)

    @functools.wraps(real_init)
    def init(self: RunTree, *args: Any, **kwargs: Any) -> None:
        traced = getattr(_announced, "traced", None)
        _announced.traced = None
        session = _active
        if session is not None:
            session.check_running()
        real_init(self, *args, **kwargs)
        if session is not None:
            session.open(self, traced)
        elif _left_behind(str(self.trace_id)):
            raise Stopped(self.name, OVER)

    @functools.wraps(real_end)
    def end(self: RunTree, **kwargs: Any) -> None:
        plan = _active.closing(self) if _active is not None else None
        if plan is not None:
            # The record's own words, and no usage: this answer cost nothing.
            self.extra.get("metadata", {}).pop("usage_metadata", None)
            if plan.failure is not None:
                kwargs["error"] = plan.failure.recorded
            else:
                kwargs["outputs"] = plan.shown
        real_end(self, **kwargs)

    traceable.__orrery_replay__ = True  # type: ignore[attr-defined]
    run_helpers.traceable = traceable
    RunTree.__init__ = init  # type: ignore[method-assign]
    RunTree.end = end  # type: ignore[method-assign]


def _wrap(
    real_traceable: Callable[..., Any],
    fn: Callable[..., Any],
    args: tuple[Any, ...],
    kwargs: dict[str, Any],
) -> Any:
    kind = args[0] if args and isinstance(args[0], str) else kwargs.get("run_type") or "chain"
    generates = inspect.isgeneratorfunction(fn) or inspect.isasyncgenfunction(fn)
    reduces = kwargs.get("reduce_fn") is not None
    traced = Traced(
        fn=fn,
        name=str(kwargs.get("name") or getattr(fn, "__name__", type(fn).__name__)),
        kind=kind,
        process_inputs=kwargs.get("process_inputs"),
        shapes_outputs=kwargs.get("process_outputs") is not None,
        streams=generates or reduces,
        left_open=reduces and not generates,
    )
    functions.add(traced)

    # The SDK calls this right before it builds the step, in the same thread. It
    # tells the step's constructor that this function can be answered.
    def process_inputs(inputs: dict[str, Any]) -> dict[str, Any]:
        _announced.traced = traced
        return traced.process_inputs(inputs) if traced.process_inputs else inputs

    handled = (*(kwargs.get("exceptions_to_handle") or ()), Stopped)
    options = {**kwargs, "process_inputs": process_inputs, "exceptions_to_handle": handled}
    return real_traceable(*args, **options)(_gate(traced))


class _Step:
    """A call that has a step in the trace, about to run its code."""

    def __init__(self, traced: Traced, args: tuple[Any, ...], kwargs: dict[str, Any]) -> None:
        self.args, self.kwargs = args, kwargs
        self.plan = Plan("ran")
        session = _active
        if session is None:
            if _left_behind(None):
                raise Stopped(traced.name, OVER)
            return
        self.plan = session.enter(traced, run_helpers.get_current_run_tree(), args, kwargs)
        if self.plan.changed:
            try:
                self.args, self.kwargs = _values.bind(traced.fn, args, kwargs, self.plan.changed)
            except CannotGiveBack as cannot:
                raise session.halt(
                    traced, self.plan, f"the edit does not fit the function: {cannot}"
                ) from cannot

    def answer(self) -> Any:
        if self.plan.failure is not None:
            raise self.plan.failure
        return self.plan.value


def _gate(traced: Traced) -> Callable[..., Any]:
    """``traced.fn`` behind the replay, as the same kind of function."""
    fn = traced.fn

    if inspect.isasyncgenfunction(fn):

        @functools.wraps(fn)
        async def items(*args: Any, **kwargs: Any) -> AsyncIterator[Any]:
            step = _Step(traced, args, kwargs)
            async with aclosing(fn(*step.args, **step.kwargs)) as source:
                async for item in source:
                    yield item

        return items

    if inspect.isgeneratorfunction(fn):

        @functools.wraps(fn)
        def pieces(*args: Any, **kwargs: Any) -> Generator[Any, Any, Any]:
            step = _Step(traced, args, kwargs)
            return (yield from fn(*step.args, **step.kwargs))

        return pieces

    if run_helpers.is_async(fn):

        @functools.wraps(fn)
        async def later(*args: Any, **kwargs: Any) -> Any:
            step = _Step(traced, args, kwargs)
            return step.answer() if step.plan.answered else await fn(*step.args, **step.kwargs)

        return later

    @functools.wraps(fn)
    def now(*args: Any, **kwargs: Any) -> Any:
        step = _Step(traced, args, kwargs)
        return step.answer() if step.plan.answered else fn(*step.args, **step.kwargs)

    return now
