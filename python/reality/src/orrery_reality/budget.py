"""Persistent run budget and subscription guards, checked before every real call.

The ledger is append-only JSON Lines under target/real-llm/. A reservation is
written before a process starts and is never refunded, so crashes and failed
runs still count. A stop row is permanent: no code path clears it, and a human
has to decide what happens next.

Haiku has a run cap. Codex has none: its one stop is a fall in credits.balance
below the value read at the start, because that means paid credits are being
spent. used_percent is recorded for information and stops nothing.
"""

import fcntl
import json
import os
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from decimal import Decimal, InvalidOperation
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[4]
STATE = ROOT / "target/real-llm"
CODEX_SESSIONS = Path.home() / ".codex/sessions"

HAIKU = "claude-haiku-5-5"
LUNA = "gpt-6-luna"
TERRA = "gpt-6.1-terra"
PROVIDERS = {HAIKU: "claude", LUNA: "codex", TERRA: "codex"}
RUN_CAPS = {HAIKU: 300}
ROLLOUT_SCAN_LIMIT = 40


class BudgetStop(RuntimeError):
    """A guard refused a run. Keep existing evidence, report it, never relax it."""


@dataclass(frozen=True)
class Reservation:
    model: str
    run_id: str
    ordinal: int


@dataclass(frozen=True)
class CodexLimits:
    balance: Decimal | None
    used_percent: float | None
    source: str


def _rollouts(sessions: Path) -> list[Path]:
    paths = [path for path in sessions.rglob("rollout-*.jsonl") if path.is_file()]
    return sorted(paths, key=lambda path: path.stat().st_mtime_ns, reverse=True)


def rate_limits_in(path: Path) -> dict[str, Any] | None:
    """Return the last rate_limits object of one rollout, or None when it has none."""
    found: dict[str, Any] | None = None
    with path.open(encoding="utf-8", errors="replace") as lines:
        for line in lines:
            if '"rate_limits"' not in line:
                continue
            try:
                value = json.loads(line)
            except ValueError:
                continue
            payload = value.get("payload") if isinstance(value, dict) else None
            limits = payload.get("rate_limits") if isinstance(payload, dict) else None
            if isinstance(limits, dict):
                found = limits
    return found


def read_codex_limits(sessions: Path = CODEX_SESSIONS) -> CodexLimits:
    """Read the newest rate_limits event. No event at all refuses the run, not a pass."""
    for path in _rollouts(sessions)[:ROLLOUT_SCAN_LIMIT]:
        limits = rate_limits_in(path)
        if limits is None:
            continue
        primary = limits.get("primary")
        credits = limits.get("credits")
        used = primary.get("used_percent") if isinstance(primary, dict) else None
        balance: Decimal | None = None
        if isinstance(credits, dict) and credits.get("balance") is not None:
            try:
                balance = Decimal(str(credits["balance"]))
            except InvalidOperation as error:
                raise BudgetStop("codex credits.balance is not a number") from error
        return CodexLimits(
            balance, float(used) if isinstance(used, int | float) else None, path.name
        )
    raise BudgetStop("no codex rollout carries a rate_limits event")


class Budget:
    def __init__(self, directory: Path = STATE, sessions: Path = CODEX_SESSIONS) -> None:
        self.directory = directory
        self.sessions = sessions
        self.ledger = directory / "budget.jsonl"
        self.lock = directory / "budget.lock"

    @contextmanager
    def _locked(self) -> Iterator[None]:
        self.directory.mkdir(parents=True, exist_ok=True)
        with self.lock.open("a") as handle:
            fcntl.flock(handle, fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(handle, fcntl.LOCK_UN)

    def rows(self) -> list[dict[str, Any]]:
        if not self.ledger.exists():
            return []
        result = []
        for line in self.ledger.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            value = json.loads(line)
            if not isinstance(value, dict):
                raise BudgetStop("budget ledger is corrupt")
            result.append(value)
        return result

    def _append(self, row: dict[str, Any]) -> None:
        full = {"at_us": time.time_ns() // 1000, "pid": os.getpid(), **row}
        with self.ledger.open("a", encoding="utf-8") as ledger:
            ledger.write(json.dumps(full, sort_keys=True) + "\n")
            ledger.flush()
            os.fsync(ledger.fileno())

    def used(self, model: str) -> int:
        return sum(row["event"] == "reserve" and row["model"] == model for row in self.rows())

    def stopped(self, provider: str) -> str | None:
        for row in self.rows():
            if row["event"] == "stop" and row["provider"] == provider:
                return str(row["reason"])
        return None

    def _baseline(self, limits: CodexLimits) -> Decimal | None:
        for row in self.rows():
            if row["event"] == "credit_baseline":
                return Decimal(str(row["balance"]))
        if limits.balance is not None:
            self._append({"event": "credit_baseline", "balance": str(limits.balance)})
        return limits.balance

    def _codex_reading(self) -> tuple[CodexLimits, str | None]:
        """Read the rollouts once, returning the reading and any credit violation."""
        limits = read_codex_limits(self.sessions)
        baseline = self._baseline(limits)
        if baseline is not None and (limits.balance is None or limits.balance < baseline):
            return limits, f"codex credits.balance {limits.balance} fell below its start {baseline}"
        return limits, None

    def reserve(self, model: str, run_id: str) -> Reservation:
        """Refuse or count one CLI run. The caller starts the process only after this."""
        if model not in PROVIDERS:
            raise BudgetStop(f"model {model} is not a permitted tester or judge model")
        provider = PROVIDERS[model]
        with self._locked():
            reason = self.stopped(provider)
            if reason is not None:
                raise BudgetStop(f"{provider} is stopped: {reason}")
            used = self.used(model)
            cap = RUN_CAPS.get(model)
            if cap is not None and used >= cap:
                raise BudgetStop(f"{model} used its {cap} runs")
            row: dict[str, Any] = {
                "event": "reserve",
                "model": model,
                "provider": provider,
                "run": run_id,
            }
            if provider == "codex":
                limits, violation = self._codex_reading()
                if violation is not None:
                    self._append({"event": "stop", "provider": provider, "reason": violation})
                    raise BudgetStop(violation)
                row["codex_used_percent"] = limits.used_percent
                row["codex_balance"] = None if limits.balance is None else str(limits.balance)
            self._append(row)
            return Reservation(model, run_id, used + 1)

    def finish(self, reservation: Reservation, status: str) -> None:
        """Record the outcome, then recheck Codex so the next run sees a fresh reading."""
        provider = PROVIDERS[reservation.model]
        with self._locked():
            row: dict[str, Any] = {"event": "finish", "run": reservation.run_id, "status": status}
            violation = None
            if provider == "codex":
                try:
                    limits, violation = self._codex_reading()
                except BudgetStop as stop:
                    row["codex_reading_error"] = str(stop)
                else:
                    row["codex_used_percent"] = limits.used_percent
                    row["codex_balance"] = None if limits.balance is None else str(limits.balance)
            self._append(row)
            if violation is not None and self.stopped(provider) is None:
                self._append({"event": "stop", "provider": provider, "reason": violation})

    def stop(self, provider: str, reason: str) -> None:
        with self._locked():
            if self.stopped(provider) is None:
                self._append({"event": "stop", "provider": provider, "reason": reason})

    def summary(self) -> dict[str, Any]:
        rows = self.rows()
        baseline = [row for row in rows if row["event"] == "credit_baseline"]
        percents = [
            row["codex_used_percent"] for row in rows if row.get("codex_used_percent") is not None
        ]
        return {
            "models": {
                model: {"used": self.used(model), "cap": RUN_CAPS.get(model)} for model in PROVIDERS
            },
            "stops": [row for row in rows if row["event"] == "stop"],
            "credit_baseline": baseline[0]["balance"] if baseline else None,
            "codex_used_percent_last": percents[-1] if percents else None,
        }
