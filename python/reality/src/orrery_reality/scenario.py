"""Synthetic projects an agent works on. Nothing here is taken from a real repository."""

from dataclasses import dataclass, field


@dataclass(frozen=True)
class Scenario:
    name: str
    prompt: str
    files: dict[str, str]
    tools: tuple[str, ...] = ("Read", "Edit", "Write")
    writes: bool = True
    max_turns: int = 12
    expected_changes: dict[str, list[str]] = field(default_factory=dict)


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

SCENARIOS = {scenario.name: scenario for scenario in (FIX_CALC,)}
