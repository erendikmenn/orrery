"""Evidence written on another machine, read on this one.

A case keeps the absolute paths of the checkout that captured it, so a campaign that
moved to another machine still names the old home. Everything under the state directory
keeps its place inside it, and that is what makes such a path usable here.
"""

import json
from pathlib import Path
from typing import Any

from .budget import STATE

STATE_PARTS = ("target", "real-llm")


def state_path(recorded: str | Path) -> Path:
    """A recorded path under this checkout's state; any other path stays what it is."""
    parts = Path(recorded).parts
    for index in range(len(parts) - len(STATE_PARTS), -1, -1):
        if parts[index : index + len(STATE_PARTS)] == STATE_PARTS:
            return STATE.joinpath(*parts[index + len(STATE_PARTS) :])
    return Path(recorded)


def read_case(path: Path) -> dict[str, Any]:
    """One case file, with its paths valid on this machine."""
    item: dict[str, Any] = json.loads(path.read_text(encoding="utf-8"))
    case = item["case"]
    for key in ("directory", "ledger"):
        if key in case:
            case[key] = str(state_path(case[key]))
    return item
