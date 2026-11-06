"""Offline stand-ins built from committed real samples."""

from pathlib import Path

from .process import Finished, Line

SAMPLES = Path(__file__).parents[2] / "samples"


def finished(name: str) -> Finished:
    """A real stream with a synthetic arrival clock, one millisecond per line."""
    text = (SAMPLES / name).read_text(encoding="utf-8").splitlines()
    lines = tuple(Line(1_000_000 + index * 1000, line) for index, line in enumerate(text))
    return Finished(lines, "", 0, False, 1_000_000, 1_000_000 + len(text) * 1000)
