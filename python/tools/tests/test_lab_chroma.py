"""A CrewAI lab run fails if it started a Chroma client. Synthetic module names only:
nothing here imports crewai or chromadb."""

from __future__ import annotations

import importlib
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab"))
run_app = importlib.import_module("orrery_lab.run_app")
tripwire = importlib.import_module("orrery_lab.tripwire")

# Written out: a list read from the set would follow it when a module left it.
CLIENT_MODULES = (
    "chromadb_rust_bindings",
    "chromadb.api.rust",
    "chromadb.api.fastapi",
    "chromadb.api.async_fastapi",
)


@pytest.mark.parametrize("module", CLIENT_MODULES)
def test_a_client_module_trips_the_wire(module: str) -> None:
    assert tripwire.started_clients(["crewai", module]) == [module]


def test_what_crewai_imports_at_load_time_does_not_trip_it() -> None:
    assert (
        tripwire.started_clients(
            ["crewai", "chromadb", "chromadb.api", "chromadb.api.client", "chromadb.config"]
        )
        == []
    )


def test_every_tripped_module_is_named_in_order() -> None:
    assert tripwire.started_clients(reversed(sorted(tripwire.CLIENT_MODULES))) == sorted(
        tripwire.CLIENT_MODULES
    )


@pytest.fixture
def child(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    """`run_app.main` with its framework, exporter and orrery replaced; returns the result path."""
    result = tmp_path / "result.json"
    monkeypatch.setenv("ORRERY_LAB_RESULT", str(result))
    client = SimpleNamespace(close=lambda: None, ledger={})
    memory = SimpleNamespace(get_finished_spans=lambda: [])
    provider = SimpleNamespace(force_flush=lambda: None, shutdown=lambda: None)

    def app(*_args: Any) -> str:
        return str(run_app.STATUS)

    monkeypatch.setattr(run_app, "environment", lambda: ("http://orrery", "", ""))
    monkeypatch.setattr(run_app, "protect_egress", list)
    monkeypatch.setattr(run_app, "RecordingClient", lambda _endpoint: client)
    monkeypatch.setattr(run_app, "telemetry", lambda *_args: (provider, memory))
    monkeypatch.setattr(run_app, "APPS", {"crewai": app, "smolagents": app})
    monkeypatch.setattr(
        run_app,
        "reconcile_otlp",
        lambda *_args: [{"run_type": "llm", "parent_run_id": "root"}],
    )
    return result


def run(monkeypatch: pytest.MonkeyPatch, app: str) -> None:
    monkeypatch.setattr(sys, "argv", ["run_app", app])
    run_app.main()


def test_a_crewai_run_without_a_client_finishes(
    child: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    run(monkeypatch, "crewai")
    assert child.is_file()


def test_a_crewai_run_that_started_a_client_fails_and_reports_nothing(
    child: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setitem(sys.modules, "chromadb.api.rust", SimpleNamespace())
    with pytest.raises(AssertionError, match=r"chromadb\.api\.rust"):
        run(monkeypatch, "crewai")
    assert not child.exists()


def test_another_app_is_not_held_to_the_crewai_wire(
    child: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setitem(sys.modules, "chromadb.api.rust", SimpleNamespace())
    run(monkeypatch, "smolagents")
    assert child.is_file()
