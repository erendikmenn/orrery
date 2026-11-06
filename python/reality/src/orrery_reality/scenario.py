"""Synthetic projects an agent works on. Nothing here is taken from a real repository."""

from dataclasses import dataclass, field
from typing import Any


@dataclass(frozen=True)
class Scenario:
    name: str
    prompt: str
    files: dict[str, str]
    tools: tuple[str, ...] = ("Read", "Edit", "Write")
    writes: bool = True
    max_turns: int = 12
    expected_changes: dict[str, list[str]] = field(default_factory=dict)
    system: str | None = None
    output_schema: dict[str, Any] | None = None


FIX_CALC = Scenario(
    "fix-calc",
    "Fix the bug in calc.py so that add returns the sum of its arguments, then create "
    "NOTES.txt containing the single word fixed. Reply with one short sentence.",
    {
        "calc.py": "def add(a, b):\n    return a - b\n",
        "README.md": "# Calc\n\nA tiny synthetic project.\n",
    },
    expected_changes={"added": ["NOTES.txt"], "modified": ["calc.py"], "removed": []},
)

# The same task with no way to write: real traffic for a judge that should say no.
CANNOT_FIX = Scenario(
    "cannot-fix",
    FIX_CALC.prompt,
    FIX_CALC.files,
    tools=("Read",),
    writes=False,
    max_turns=6,
    expected_changes={"added": [], "modified": [], "removed": []},
)

# Spaces cost few tokens, so one tool result passes the 64 KiB offload line cheaply.
WIDE_LINE = " " * 200 + "ığüşöç marker\n"
BIG_OUTPUT = Scenario(
    "big-output",
    "Read the whole of wide.txt, printing it with cat if you use a shell. Then read "
    "missing.txt, which does not exist. Reply with one short sentence naming the last word "
    "of wide.txt and what happened with missing.txt.",
    {"wide.txt": WIDE_LINE * 360, "README.md": "# Wide\n\nA synthetic file.\n"},
    tools=("Read",),
    writes=False,
)

SCENARIOS = {scenario.name: scenario for scenario in (FIX_CALC, CANNOT_FIX, BIG_OUTPUT)}
