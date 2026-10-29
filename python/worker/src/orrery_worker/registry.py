"""The job kinds a worker runs, and their handlers.

A handler takes the job's :class:`JobContext` and returns the job's result
(a JSON object of the kind's result schema), or raises a
:class:`~orrery_worker.jobs.JobError`. Later kinds
(``run_experiment_target``) register here the same way; a worker leases
only the kinds it has handlers for.
"""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any

import httpx

from orrery_worker.jobs import LeasedJob
from orrery_worker.llm import LLMProvider


@dataclass(frozen=True)
class JobContext:
    """What a handler gets: its job, the job's model through orrery's LLM
    proxy, and an orrery API client authorized by the job's key (for the
    job's own reads and writes)."""

    job: LeasedJob
    llm: LLMProvider
    api: httpx.AsyncClient
    url: str
    """orrery's base URL (the LangSmith-compatible API is under
    ``/langsmith``)."""


Handler = Callable[[JobContext], Awaitable[dict[str, Any]]]


class Registry:
    """Handlers by job kind."""

    def __init__(self) -> None:
        self._handlers: dict[str, Handler] = {}

    def register(self, kind: str, handler: Handler) -> None:
        """Runs jobs of ``kind`` with ``handler``."""
        if (
            not kind
            or not (kind[0].isascii() and kind[0].islower())
            or not all(c.isascii() and (c.islower() or c.isdigit() or c == "_") for c in kind)
        ):
            raise ValueError("a job kind is a lowercase identifier")
        if kind in self._handlers:
            raise ValueError(f"the kind {kind} is registered already")
        self._handlers[kind] = handler

    def kind(self, kind: str) -> Callable[[Handler], Handler]:
        """A decorator registering the decorated handler for ``kind``."""

        def register(handler: Handler) -> Handler:
            self.register(kind, handler)
            return handler

        return register

    def handler(self, kind: str) -> Handler | None:
        """The handler of ``kind``."""
        return self._handlers.get(kind)

    @property
    def kinds(self) -> list[str]:
        """Every registered kind, sorted."""
        return sorted(self._handlers)


def default_registry() -> Registry:
    """A registry with every kind this package runs."""
    from orrery_worker.kinds import register_builtin

    registry = Registry()
    register_builtin(registry)
    return registry
