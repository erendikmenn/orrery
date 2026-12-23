"""``orrery-replay <replay id> module:function [--allow NAME]... [--by-order]``"""

from __future__ import annotations

import argparse
import asyncio
import importlib
import inspect
import json
import os
import sys
import traceback
from collections import Counter
from collections.abc import Callable
from typing import Any

# Before anything of the agent's: this wraps the SDK it traces with.
import orrery_replay

from . import _hook, _record, _values
from ._errors import CannotGiveBack, ReplayError, Stopped
from ._record import Place, Recording
from ._replay import run
from ._session import Session

FAILED, REFUSED, STOPPED = 1, 2, 3


def main(argv: list[str] | None = None) -> int:
    options = _parser().parse_args(argv)
    # As `python -m` would: the agent is found from where the command runs.
    sys.path.insert(0, os.getcwd())
    # A thread without a context of its own follows this and not the replay's.
    os.environ["LANGSMITH_TRACING"] = "true"
    try:
        return _run(options)
    except Stopped as stop:
        _say(f"Stopped at {stop}")
        return STOPPED
    except ReplayError as error:
        _say(str(error))
        return REFUSED
    finally:
        _hook.close()


def _run(options: argparse.Namespace) -> int:
    import langsmith

    client = langsmith.Client()
    recording = _record.read(client, options.replay_id)
    session = Session(recording, client, options.allow, options.by_order)
    failed = False
    with run(session) as replay:
        agent = _load(options.agent)
        session.check_functions()
        try:
            args, kwargs = _values.call_with(agent, recording.root.inputs)
        except (CannotGiveBack, ValueError) as error:
            raise ReplayError(
                f"{options.agent} cannot be called with what the trace recorded: {error}. "
                "Call the agent yourself inside `with orrery_replay.replay(...)`."
            ) from error
        _introduce(recording, options.allow)
        try:
            result = _call(agent, args, kwargs)
        except Exception:
            # The agent's own failure is a result too: the trace has it.
            traceback.print_exc()
            failed = True
    counts = Counter(mark for _, mark in replay.steps)
    _say(
        f"Done: {counts['recorded']} steps from the trace, {counts['edited']} edited, "
        f"{counts['ran']} ran. New trace: {replay.trace_id}"
    )
    if failed:
        return FAILED
    print(result if isinstance(result, str) else json.dumps(_values.as_json(result), indent=2))
    return 0


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="orrery-replay",
        description="Runs an agent again from an edited step of its orrery trace. "
        "Steps before the edited one are answered from the trace.",
        epilog="orrery is found through LANGSMITH_ENDPOINT and LANGSMITH_API_KEY.",
    )
    parser.add_argument("replay_id", help="the replay, as the trace page shows it")
    parser.add_argument("agent", metavar="module:function", help="the agent to call")
    parser.add_argument(
        "--allow",
        action="append",
        default=[],
        metavar="NAME",
        help="a tool that may run again after the edited step; repeat for more",
    )
    parser.add_argument(
        "--by-order",
        action="store_true",
        help="match the steps before the edited one by name and order, not by their inputs",
    )
    return parser


def _load(target: str) -> Callable[..., Any]:
    module, _, path = target.partition(":")
    if not module or not path:
        raise ReplayError(f"{target} is no function: write it as module:function.")
    try:
        found: Any = importlib.import_module(module)
    except ModuleNotFoundError as error:
        if error.name and (module == error.name or module.startswith(f"{error.name}.")):
            raise ReplayError(
                f"There is no module {module} here. Run the command where the agent runs."
            ) from error
        raise
    for name in path.split("."):
        found = getattr(found, name, None)
    if not callable(found):
        raise ReplayError(f"{module} has no function {path}.")
    return found  # type: ignore[no-any-return]


def _call(agent: Callable[..., Any], args: tuple[Any, ...], kwargs: dict[str, Any]) -> Any:
    result = agent(*args, **kwargs)
    if inspect.isawaitable(result):

        async def wait() -> Any:
            return await result

        return asyncio.run(wait())
    if inspect.isasyncgen(result):

        async def collect() -> list[Any]:
            return [item async for item in result]

        return asyncio.run(collect())
    return list(result) if inspect.isgenerator(result) else result


def _introduce(recording: Recording, allow: list[str]) -> None:
    edited = recording.edited
    what = "the answer" if recording.outputs is not None else "the inputs"
    _say(f"Running the agent again with {what} of {edited.shown} changed.")
    holds = [step.name for step in recording.steps if step.place is Place.HOLDS]
    if holds:
        _say(
            f"Code of {', '.join(dict.fromkeys(holds))} that no step traces runs again: "
            "a write to a database there happens twice."
        )
    _say(f"May run again: {', '.join(allow)}." if allow else "No tool may run again unasked.")


def _say(text: str) -> None:
    print(_values.printable(text), file=sys.stderr)


if __name__ == "__main__":
    # `python -m` names this module `__main__`; the package is loaded either way.
    assert orrery_replay
    sys.exit(main())
