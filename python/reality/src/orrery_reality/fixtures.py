"""Offline stand-ins built from committed real samples."""

from pathlib import Path

from .budget import Budget
from .process import Finished, Line

SAMPLES = Path(__file__).parents[2] / "samples"


def finished(name: str) -> Finished:
    """A real stream with a synthetic arrival clock, one millisecond per line."""
    text = (SAMPLES / name).read_text(encoding="utf-8").splitlines()
    lines = tuple(Line(1_000_000 + index * 1000, line) for index, line in enumerate(text))
    return Finished(lines, "", 0, False, 1_000_000, 1_000_000 + len(text) * 1000)


def opened_budget(directory: Path, sessions: Path) -> Budget:
    """A test's own ledger, opened on nothing spent, with a ChatGPT sign-in beside it."""
    directory.mkdir(parents=True, exist_ok=True)
    auth = directory / "auth.json"
    auth.write_text('{"auth_mode": "chatgpt", "OPENAI_API_KEY": null}\n', encoding="utf-8")
    budget = Budget(directory, sessions, auth)
    budget.open_ledger(0)
    return budget
