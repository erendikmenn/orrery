"""Clock anchors recognize Python 3.12 type parameters without losing guards."""

from __future__ import annotations

import ast
import importlib
import sys
from pathlib import Path

import pytest

PYTHON = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PYTHON))
validate_time_sources = importlib.import_module("tools.registry.time_sources").validate_time_sources


def test_generic_python_clock_anchor_keeps_name_and_exact_line_guards(tmp_path: Path) -> None:
    source = "async def persist[T](call: T) -> T:\n    await sleep(1)\n    return call\n"
    ast.parse(source)
    (tmp_path / "worker.py").write_text(source)
    inventory = tmp_path / "time-sources.toml"
    record = """schema_version = 1
[[source]]
id = "worker"
file = "worker.py"
criterion_ids = ["WRK-017"]
controls = "Retry delay."
test_control = "Replace sleep."
sites = [{ function = "persist", line = 2, code = "await sleep(1)" }]
"""
    inventory.write_text(record)
    result = validate_time_sources(inventory, {"WRK-017"}, tmp_path)
    assert result["files"] == 1
    assert result["sites"] == 1
    inventory.write_text(record.replace('function = "persist"', 'function = "missing"'))
    with pytest.raises(ValueError, match="unknown time source function"):
        validate_time_sources(inventory, {"WRK-017"}, tmp_path)
    inventory.write_text(record.replace("await sleep(1)", "await sleep(2)"))
    with pytest.raises(ValueError, match="stale time source anchor"):
        validate_time_sources(inventory, {"WRK-017"}, tmp_path)
