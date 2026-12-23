"""``with replay(id):`` around the agent's own call."""

from __future__ import annotations

from collections.abc import Collection, Iterator
from contextlib import contextmanager

import langsmith
from langsmith import tracing_context

from . import _hook, _record
from ._errors import ReplayError
from ._session import Mark, Session


class Replay:
    """A replay that is running, or has ended."""

    def __init__(self, session: Session) -> None:
        self._session = session

    @property
    def trace_id(self) -> str | None:
        """The new trace, once its first step began."""
        return next(iter(self._session.trace_ids), None)

    @property
    def steps(self) -> list[tuple[str, Mark]]:
        """Each step's name and what happened: recorded, edited, ran or stopped."""
        return self._session.steps


@contextmanager
def replay(
    replay_id: str,
    *,
    allow: Collection[str] = (),
    by_order: bool = False,
    client: langsmith.Client | None = None,
) -> Iterator[Replay]:
    """Runs the agent called in this block again, from the edited step of ``replay_id``.

    ``allow`` names the tools that may run after it. Any other asks in the
    terminal, and without one stops the replay. ``by_order`` matches the steps
    before the edited one by name and order when their inputs never repeat, such
    as a prompt with the time in it.
    """
    if isinstance(allow, str):
        raise TypeError("allow takes a list of names")
    client = client or langsmith.Client()
    recording = _record.read(client, replay_id)
    with run(Session(recording, client, allow, by_order)) as running:
        running._session.check_functions()
        yield running


@contextmanager
def run(session: Session) -> Iterator[Replay]:
    """The block in which steps belong to ``session``."""
    _record.check(session.recording)
    if _hook.active() is not None:
        raise ReplayError("Another replay is running in this process. One runs at a time.")
    try:
        with (
            _hook.within(session),
            tracing_context(
                enabled=True,
                client=session.client,
                project_name=session.recording.project,
                parent=False,
            ),
        ):
            yield Replay(session)
        # An agent can lose the stop: in a thread nobody waits for, in a bare except.
        session.check_running()
        if not session.reached:
            raise ReplayError(
                f"The agent finished without reaching the edited step, "
                f"{session.recording.edited.shown}."
            )
    finally:
        session.client.flush()
