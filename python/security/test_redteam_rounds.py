"""The red-team round's verdict (scripts/security.sh redteam): only a round whose
selected surfaces all completed can be dry, so ``summary.json`` alone never passes a
crashed round."""

from __future__ import annotations

import json
import re
import shutil
from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast

import pytest

from security.redteam import rounds
from security.redteam.core import Probe, Round


class FakeStub:
    def __init__(self) -> None:
        self.stop = False
        self.seen: list[Any] = []
        self.canary_hits = 0

    def close(self) -> None:
        self.stop = True


class FakeRound:
    """A round without a stack: ``start`` fails when ``crash`` says so."""

    crash = ""

    def __init__(self, number: int, seed: int, out: Path, settings: dict[str, str]) -> None:
        self.base = 20000
        self.out = out
        out.mkdir(parents=True, exist_ok=True)
        self.stack = SimpleNamespace(directory=out)
        self.current = ("", "")
        self.violations: list[str] = []

    def start(self) -> None:
        if self.crash == "start":
            raise RuntimeError("the stack did not start")

    def worker_token(self, name: str) -> str:
        return "token"

    def log_offsets(self) -> dict[str, int]:
        return {}

    def healthy(self) -> str | None:
        return None

    def log_findings(self, offsets: dict[str, int]) -> list[str]:
        return []

    def close(self) -> None:
        pass


def quiet(surface: str) -> list[Probe]:
    return [Probe(surface, f"p{i}", lambda: None) for i in range(rounds.MIN_PROBES)]


@pytest.fixture
def fake(monkeypatch: pytest.MonkeyPatch) -> type[FakeRound]:
    monkeypatch.setattr(rounds, "Round", FakeRound)
    monkeypatch.setattr(rounds, "serve", lambda stub_port, canary_port: FakeStub())
    monkeypatch.setattr(rounds, "grpc_probes", lambda r, token: {})
    monkeypatch.setattr(rounds, "anonymous", lambda r: quiet("anonymous"))

    def broken(r: Any, slot: int, measured: dict[str, Any]) -> list[Probe]:
        raise RuntimeError("the sandbox surface did not build")

    monkeypatch.setattr(rounds, "sandbox", broken)
    monkeypatch.setattr(FakeRound, "crash", "")
    return FakeRound


def summary(out: Path) -> dict[str, Any]:
    data: dict[str, Any] = json.loads((out / "summary.json").read_text())
    return data


def test_a_round_whose_stack_never_starts_is_not_dry(
    fake: type[FakeRound], monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # Review finding: the finally block wrote "dry": true for a round that
    # crashed before any probe ran (an empty "surfaces" object).
    monkeypatch.setattr(fake, "crash", "start")
    with pytest.raises(RuntimeError, match="did not start"):
        rounds.main(["--round", "1", "--out", str(tmp_path)])
    written = summary(tmp_path)
    assert written["surfaces"] == {}
    assert written["completed"] is False
    assert written["dry"] is False
    assert written["error"] == "RuntimeError: the stack did not start"


def test_a_round_whose_surface_crashes_is_not_dry(fake: type[FakeRound], tmp_path: Path) -> None:
    # The first surface completed quietly, then a surface builder raised
    # outside any probe: the partial summary must not read as a dry round.
    argv = ["--round", "2", "--out", str(tmp_path), "--surface", "anonymous"]
    with pytest.raises(RuntimeError, match="did not build"):
        rounds.main([*argv, "--surface", "code-sandbox"])
    written = summary(tmp_path)
    assert written["surfaces"]["anonymous"]["probes"] == rounds.MIN_PROBES
    assert "code-sandbox" not in written["surfaces"]
    assert written["completed"] is False
    assert written["dry"] is False


def test_a_quiet_round_that_completes_is_dry(fake: type[FakeRound], tmp_path: Path) -> None:
    with pytest.raises(SystemExit) as exited:
        rounds.main(["--round", "3", "--out", str(tmp_path), "--surface", "anonymous"])
    assert exited.value.code == 0
    written = summary(tmp_path)
    assert written["completed"] is True
    assert written["dry"] is True
    assert "error" not in written


class LoggedRound(FakeRound):
    stage = ""

    def __init__(self, number: int, seed: int, out: Path, settings: dict[str, str]) -> None:
        super().__init__(number, seed, out, settings)
        self.secrets: list[str] = []
        self.injected = False

    def write_error(self) -> None:
        with (self.stack.directory / "local.jsonl").open("a") as log:
            log.write('{"level":"ERROR","fields":{"message":"synthetic round log"}}\n')
        self.injected = True

    def start(self) -> None:
        super().start()
        (self.stack.directory / "local.jsonl").touch()
        if self.stage == "initialization":
            self.write_error()

    def log_offsets(self) -> dict[str, int]:
        return Round.log_offsets(cast(Round, self))

    def log_findings(self, offsets: dict[str, int]) -> list[str]:
        found = Round.log_findings(cast(Round, self), offsets)
        if self.stage == "between-inspections" and not self.injected:
            self.write_error()
        return found

    def close(self) -> None:
        if self.stage == "shutdown":
            self.write_error()


@pytest.mark.parametrize("stage", ["initialization", "between-inspections", "shutdown"])
def test_complete_log_inspection_catches_every_round_phase(
    fake: type[FakeRound], monkeypatch: pytest.MonkeyPatch, tmp_path: Path, stage: str
) -> None:
    monkeypatch.setattr(rounds, "Round", LoggedRound)
    monkeypatch.setattr(LoggedRound, "stage", stage)
    monkeypatch.setattr(rounds, "revoked_expired", lambda r: quiet("revoked-expired"))
    with pytest.raises(SystemExit) as exited:
        rounds.main(
            [
                "--round",
                "4",
                "--out",
                str(tmp_path),
                "--surface",
                "anonymous",
                "--surface",
                "revoked-expired",
            ]
        )
    assert exited.value.code == 1
    written = summary(tmp_path)
    assert written["completed"] is True
    assert written["dry"] is False
    assert any(
        "synthetic round log" in log
        for candidate in written["candidates"]
        for log in candidate.get("logs", [])
    )
    assert "synthetic round log" in (tmp_path / "server-local.jsonl").read_text()


@pytest.mark.parametrize("failure", ["close", "listener", "observation", "copy"])
def test_failed_finalization_never_writes_a_dry_summary(
    fake: type[FakeRound], monkeypatch: pytest.MonkeyPatch, tmp_path: Path, failure: str
) -> None:
    if failure == "close":

        def close(self: FakeRound) -> None:
            raise RuntimeError("round close failed")

        monkeypatch.setattr(fake, "close", close)
    elif failure == "listener":

        def close_listener(self: FakeStub) -> None:
            raise RuntimeError("round listener failed")

        monkeypatch.setattr(FakeStub, "close", close_listener)
    elif failure == "observation":
        calls = 0

        def observe(self: FakeRound, offsets: dict[str, int]) -> list[str]:
            nonlocal calls
            calls += 1
            if calls == 2:
                raise RuntimeError("round log observation failed")
            return []

        monkeypatch.setattr(fake, "log_findings", observe)
    else:

        def start(self: FakeRound) -> None:
            (self.stack.directory / "local.jsonl").touch()

        def copy(source: Path, target: Path) -> None:
            raise RuntimeError("round log copy failed")

        monkeypatch.setattr(fake, "start", start)
        monkeypatch.setattr(shutil, "copy", copy)
    expected = {
        "close": "round close failed",
        "listener": "round listener failed",
        "observation": "round log observation failed",
        "copy": "round log copy failed",
    }[failure]
    with pytest.raises(RuntimeError, match=re.escape(expected)):
        rounds.main(["--round", "5", "--out", str(tmp_path), "--surface", "anonymous"])
    written = summary(tmp_path)
    assert written["completed"] is False
    assert written["dry"] is False
    assert written["error"] == f"RuntimeError: {expected}"


def test_a_server_lost_after_the_last_surface_cannot_pass(
    fake: type[FakeRound], monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    calls = 0

    def healthy(self: FakeRound) -> str | None:
        nonlocal calls
        calls += 1
        return "the server stopped after the last surface" if calls == 2 else None

    monkeypatch.setattr(fake, "healthy", healthy)
    with pytest.raises(SystemExit) as exited:
        rounds.main(["--round", "6", "--out", str(tmp_path), "--surface", "anonymous"])
    assert exited.value.code == 1
    written = summary(tmp_path)
    assert written["dry"] is False
    assert any(
        candidate.get("claim") == "the server stopped after the last surface"
        for candidate in written["candidates"]
    )


def test_listener_startup_failure_writes_an_incomplete_summary(
    fake: type[FakeRound], monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    def fail_start(port: int, canary_port: int) -> None:
        raise OSError("canary bind failed")

    monkeypatch.setattr(rounds, "serve", fail_start)
    with pytest.raises(OSError, match="canary bind failed"):
        rounds.main(["--round", "7", "--out", str(tmp_path)])
    written = summary(tmp_path)
    assert written["surfaces"] == {}
    assert written["completed"] is False
    assert written["dry"] is False
    assert written["error"] == "OSError: canary bind failed"
