"""What a replay raises."""

from __future__ import annotations

import ast
import re


class ReplayError(Exception):
    """The replay cannot start, or ended without doing what was asked."""


class CannotGiveBack(Exception):
    """A recorded or edited value cannot be turned back into what the agent expects."""


class Stopped(BaseException):
    """The replay stopped at a step, before the step's code ran.

    Not an ``Exception``: an agent that catches those around its tools must not
    carry on past a tool nobody allowed.
    """

    def __init__(self, step: str, reason: str) -> None:
        super().__init__(step, reason)
        self.step = step
        self.reason = reason

    def __str__(self) -> str:
        return f"{self.step}: {self.reason}"


class RecordedError(Exception):
    """A step failed in the original trace, so it fails again without running."""

    def __init__(self, recorded: str) -> None:
        super().__init__(_message(recorded))
        self.recorded = recorded


def _message(recorded: str) -> str:
    """What ``str()`` of the original exception said.

    The SDK records ``repr(error)`` and a traceback. An agent often hands
    ``str(error)`` to its model, which has to read as it did.
    """
    first = recorded.split("\n\n", 1)[0].strip()
    call = re.fullmatch(r"([A-Za-z_][\w.]*)\((.*)\)", first, re.DOTALL)
    if call is None:
        return first
    try:
        said = ast.literal_eval(call[2])
    except (SyntaxError, ValueError):
        return first
    if not isinstance(said, str):
        return first
    return repr(said) if call[1] == "KeyError" else said
