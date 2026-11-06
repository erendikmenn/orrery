"""Provider accounting must not double-count framework or API ancestor rollups."""

from __future__ import annotations

import importlib.util
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

spec = importlib.util.spec_from_file_location(
    "lab_audit", Path(__file__).resolve().parents[2] / "lab/orrery_lab/audit_usage.py"
)
assert spec
assert spec.loader
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


def row(
    run_id: str, parent: str | None, prompt: int | None, completion: int | None
) -> dict[str, Any]:
    return {
        "id": run_id,
        "parent_run_id": parent,
        "prompt_tokens": prompt,
        "completion_tokens": completion,
    }


def test_usage_counts_leaves_once_with_siblings_and_nested_wrappers() -> None:
    rows = [
        row("root", None, 13, 3),
        row("wrapper", "root", 5, 1),
        row("first", "wrapper", 5, 1),
        row("second", "root", 8, 2),
    ]
    assert module.leaf_usage(rows) == (13, 3)


@pytest.mark.parametrize(
    "rows",
    [
        [],
        [row("x", None, 1, None)],
        [row("x", None, -1, 2)],
        [row("x", "y", 1, 1), row("y", "x", 1, 1)],
    ],
)
def test_usage_rejects_missing_negative_or_cyclic_counts(rows: list[dict[str, Any]]) -> None:
    with pytest.raises(AssertionError):
        module.leaf_usage(rows)


def test_vercel_raw_usage_is_explicitly_distinct_from_normalized_usage() -> None:
    rows = [row("x", None, None, None)]
    rows[0]["attributes"] = {
        "span": {"gen_ai.usage.input_tokens": 5, "gen_ai.usage.output_tokens": 2}
    }
    assert module.leaf_usage(rows, vercel=True) == (5, 2)
    with pytest.raises(AssertionError, match="no usable"):
        module.leaf_usage(rows)


def test_usage_audit_rejects_provider_disagreement(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(module.api, "run", lambda *args: row("x", None, 7, 2))
    result = {
        "app": "raw-otel",
        "runs": [{"id": "x"}],
        "calls": [{"usage": {"prompt_tokens": 8, "completion_tokens": 2}}],
    }
    with pytest.raises(AssertionError):
        module.audit("http://unused", result)


@pytest.mark.parametrize(
    "arguments",
    [
        ["--duration", "nan"],
        ["--interval", "inf"],
        ["--apps", "langchain,langchain"],
        ["--apps", "unadmitted"],
        ["--output", "../../outside"],
    ],
)
def test_runner_rejects_invalid_configuration_before_io(arguments: list[str]) -> None:
    root = Path(__file__).resolve().parents[3]
    result = subprocess.run(
        [sys.executable, "-m", "orrery_lab.runner", *arguments],
        env={"PYTHONPATH": str(root / "python/lab")},
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 2
    assert "error:" in result.stderr
    assert "Traceback" not in result.stderr
