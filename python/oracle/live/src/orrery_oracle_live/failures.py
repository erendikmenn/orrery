"""Preserve a standalone trace report even when the harness itself cannot compare."""

from pathlib import Path

from orrery_oracle.model.canonical import Json, dumps
from orrery_oracle.report.render_html import render
from orrery_oracle.report.trace_report import LayerCheck, TraceReport


def write_exception(
    directory: Path,
    plan: list[Json],
    ledger: Path,
    error: Exception,
    *,
    seed: int,
    revision: str,
    endpoint: str,
) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    repro = directory / "exception.plan.json"
    repro.write_text(dumps(plan) + "\n")
    # Do not stringify arbitrary exception arguments; they may include request data.
    report = TraceReport(
        directory.name,
        "Harness exception: boundary not localized",
        plan,
        (
            LayerCheck(
                0,
                "fail",
                expected="comparison completed",
                observed=type(error).__name__,
                note="Oracle/probe exception, not a product divergence classification",
            ),
        ),
        f"uv run --project python/oracle/live orrery-oracle-live replay {repro} "
        f"--endpoint {endpoint}",
        str(ledger),
        seed=str(seed),
        commit=revision,
        lane="T5-local",
    )
    (directory / "exception.json").write_text(dumps(report.to_json()) + "\n")
    (directory / "exception.html").write_text(render(report))
