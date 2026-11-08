"""Persistent run budget and subscription guards, checked before every real call.

The ledger is append-only JSON Lines under target/real-llm/. A reservation is
written before a process starts and is never refunded, so crashes and failed
runs still count. A stop row stays for as long as the ledger does: no code path
clears it, and a human has to decide what happens next.

The ledger belongs to one checkout, and `cargo clean` removes it. So a missing or
empty ledger refuses every run: the count and the stops must not start again from
nothing. A person carries the file over, or says what was spent with `budget-open`.

Haiku has a run cap, which counts CLI processes: a session of three turns is one run
of Claude and three of Codex. Codex has no cap: its one stop is a fall in credits.balance
below the highest value read, because that means paid credits are being spent, and every
run answers for it with the reading of its own rollout. That stop sees ChatGPT sign-in
only, so Codex on an API key is refused. used_percent is recorded and stops nothing.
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
CODEX_AUTH = Path.home() / ".codex/auth.json"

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
    """The last rate_limits object of one rollout, or None. Half a reading is no reading."""
    found: dict[str, Any] | None = None
    with path.open(encoding="utf-8", errors="replace") as lines:
        for line in lines:
            if '"rate_limits"' not in line:
                continue
            try:
                value = json.loads(line)
            except ValueError as error:
                raise BudgetStop(f"rollout {path.name} has a torn rate_limits line") from error
            payload = value.get("payload") if isinstance(value, dict) else None
            limits = payload.get("rate_limits") if isinstance(payload, dict) else None
            if isinstance(limits, dict):
                found = limits
    return found


def limits_of(path: Path) -> CodexLimits | None:
    """What one rollout says, or None when it says nothing."""
    limits = rate_limits_in(path)
    if limits is None:
        return None
    primary = limits.get("primary")
    credits = limits.get("credits")
    used = primary.get("used_percent") if isinstance(primary, dict) else None
    balance: Decimal | None = None
    if isinstance(credits, dict) and credits.get("balance") is not None:
        try:
            balance = Decimal(str(credits["balance"]))
        except InvalidOperation as error:
            raise BudgetStop("codex credits.balance is not a number") from error
    return CodexLimits(balance, float(used) if isinstance(used, int | float) else None, path.name)


def read_codex_limits(
    sessions: Path = CODEX_SESSIONS, unread: frozenset[str] = frozenset()
) -> CodexLimits:
    """The newest reading before a run starts. No reading at all refuses it.

    A rollout with nothing to say is passed over, because one that is still starting looks
    the same and runs go in parallel: each answers for itself when it finishes, in
    `Budget.finish`. `unread` names the rollouts a killed run tore.
    """
    for path in _rollouts(sessions)[:ROLLOUT_SCAN_LIMIT]:
        if path.name not in unread:
            limits = limits_of(path)
            if limits is not None:
                return limits
    raise BudgetStop("no codex rollout carries a rate_limits event")


def check_codex_auth(path: Path = CODEX_AUTH) -> None:
    """Only ChatGPT sign-in moves credits.balance: an API key would bill past the stop.

    The file also holds tokens, so nothing but these two fields is read, and neither
    goes into a message.
    """
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise BudgetStop("codex sign-in cannot be read") from error
    if not isinstance(value, dict) or value.get("auth_mode") != "chatgpt":
        raise BudgetStop("codex is not signed in through ChatGPT")
    if value.get("OPENAI_API_KEY"):
        raise BudgetStop("codex holds an API key")


def reading_row(limits: CodexLimits) -> dict[str, Any]:
    return {
        "codex_used_percent": limits.used_percent,
        "codex_balance": None if limits.balance is None else str(limits.balance),
        "codex_source": limits.source,
    }


class Budget:
    def __init__(
        self,
        directory: Path = STATE,
        sessions: Path = CODEX_SESSIONS,
        auth: Path = CODEX_AUTH,
    ) -> None:
        self.directory = directory
        self.sessions = sessions
        self.auth = auth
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

    def open_ledger(self, haiku_used: int, credit_baseline: str | None = None) -> None:
        """Start a ledger, on a person's word for what the lost one held."""
        with self._locked():
            if self.ledger.exists():
                raise BudgetStop(f"{self.ledger} exists: a ledger is never opened twice")
            self._append({"event": "opened", "carried": {HAIKU: haiku_used}})
            if credit_baseline is not None:
                self._append({"event": "credit_baseline", "balance": credit_baseline})

    def used(self, model: str) -> int:
        rows = self.rows()
        carried = sum(int(r["carried"].get(model, 0)) for r in rows if r["event"] == "opened")
        return carried + sum(1 for r in rows if r["event"] == "reserve" and r["model"] == model)

    def stopped(self, provider: str) -> str | None:
        for row in self.rows():
            if row["event"] == "stop" and row["provider"] == provider:
                return str(row["reason"])
        return None

    def _baseline(self, limits: CodexLimits) -> Decimal:
        """The highest balance seen. A rise is a top-up, and any fall from it is a spend."""
        seen = [Decimal(str(r["balance"])) for r in self.rows() if r["event"] == "credit_baseline"]
        top = max(seen, default=None)
        if limits.balance is None:
            if top is None:
                raise BudgetStop("codex shows no credits.balance, so the credit stop holds nothing")
            return top
        if top is None or limits.balance > top:
            self._append({"event": "credit_baseline", "balance": str(limits.balance)})
            return limits.balance
        return top

    def _unread(self) -> frozenset[str]:
        return frozenset(row["rollout_unread"] for row in self.rows() if "rollout_unread" in row)

    def _codex_reading(self, own: CodexLimits | None = None) -> tuple[CodexLimits, str | None]:
        """A run's own reading, or the newest, with any credit violation."""
        limits = own or read_codex_limits(self.sessions, self._unread())
        baseline = self._baseline(limits)
        if limits.balance is None or limits.balance < baseline:
            return limits, f"codex credits.balance {limits.balance} fell below its start {baseline}"
        return limits, None

    def _own_reading(self, thread: str, excused: bool, row: dict[str, Any]) -> CodexLimits | None:
        """What a run's own rollout says. Only a run that spent nothing or died may say nothing."""
        paths = list(self.sessions.rglob(f"rollout-*{thread}.jsonl"))
        if len(paths) != 1:
            if excused:
                return None
            raise BudgetStop(f"expected one rollout for thread {thread}, found {len(paths)}")
        try:
            limits = limits_of(paths[0])
        except BudgetStop:
            if not excused:
                raise
            row["rollout_unread"] = paths[0].name
            return None
        if limits is None and not excused:
            raise BudgetStop(f"rollout {paths[0].name} carries no rate_limits event")
        return limits

    def reserve(self, model: str, run_id: str) -> Reservation:
        """Refuse or count one CLI run. The caller starts the process only after this."""
        if model not in PROVIDERS:
            raise BudgetStop(f"model {model} is not a permitted tester or judge model")
        provider = PROVIDERS[model]
        with self._locked():
            if not self.rows():
                raise BudgetStop(
                    f"{self.ledger} is missing or empty: carry the ledger over, or say what "
                    "was spent with `budget-open`"
                )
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
                check_codex_auth(self.auth)
                limits, violation = self._codex_reading()
                if violation is not None:
                    self._append({"event": "stop", "provider": provider, "reason": violation})
                    raise BudgetStop(violation)
                row.update(reading_row(limits))
            self._append(row)
            return Reservation(model, run_id, used + 1)

    def finish(
        self,
        reservation: Reservation,
        status: str,
        thread: str | None = None,
        excused: bool = False,
    ) -> None:
        """Record the outcome and hold a Codex run to the reading of its own rollout.

        `thread` is the session the run wrote, or None if it never got that far. `excused`
        says it reached no model or was killed, so it may leave no reading behind; any other
        run that leaves none, or half of one, stops Codex for good.
        """
        provider = PROVIDERS[reservation.model]
        with self._locked():
            row: dict[str, Any] = {"event": "finish", "run": reservation.run_id, "status": status}
            violation = None
            if provider == "codex":
                try:
                    own = self._own_reading(thread, excused, row) if thread else None
                    limits, violation = self._codex_reading(own)
                except (BudgetStop, OSError) as error:
                    row["codex_reading_error"] = str(error)
                    violation = None if excused or thread is None else str(error)
                else:
                    row.update(reading_row(limits))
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
        carried = [row["carried"] for row in rows if row["event"] == "opened"]
        percents = [
            row["codex_used_percent"] for row in rows if row.get("codex_used_percent") is not None
        ]
        return {
            "models": {
                model: {"used": self.used(model), "cap": RUN_CAPS.get(model)} for model in PROVIDERS
            },
            "stops": [row for row in rows if row["event"] == "stop"],
            "credit_baseline": baseline[0]["balance"] if baseline else None,
            "carried": carried,
            "codex_used_percent_last": percents[-1] if percents else None,
        }
