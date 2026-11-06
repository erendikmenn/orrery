"""What a real CLI run reported, in one neutral shape the trace adapters consume.

Nothing here is computed: every value comes from the CLI's own event stream.
Claude reports input tokens without its cached share and Codex reports them
with it, so `prompt_total` is the one field that makes the two comparable.
"""

import json
from collections.abc import Iterable
from dataclasses import asdict, dataclass, field
from decimal import Decimal
from pathlib import Path
from typing import Any, Literal

Provider = Literal["claude", "codex"]


@dataclass(frozen=True)
class NativeOtlp:
    """Where a CLI itself should export its spans, and the headers it should send."""

    endpoint: str
    headers: dict[str, str]
    environment: dict[str, str] = field(default_factory=dict)  # Such as a parent's TRACEPARENT.


class RunRejected(RuntimeError):
    """The stream broke a run guard. The evidence is kept and the run does not count as good."""


def events_of(lines: tuple[str, ...]) -> list[dict[str, Any]]:
    """Decode a JSON Lines stream. A line that is not a JSON object is a stream defect."""
    events: list[dict[str, Any]] = []
    for line in lines:
        if not line.strip():
            continue
        value = json.loads(line)
        if not isinstance(value, dict):
            raise RunRejected("stream line is not a JSON object")
        events.append(value)
    return events


@dataclass(frozen=True)
class Usage:
    prompt_total: int
    cache_read: int
    cache_creation: int
    output: int
    reasoning: int | None

    @property
    def total(self) -> int:
        return self.prompt_total + self.output


@dataclass(frozen=True)
class ToolCall:
    call_id: str
    name: str
    arguments: dict[str, Any]
    output: str
    is_error: bool
    start_us: int
    end_us: int
    parent_tool_id: str | None = None
    open: bool = False


@dataclass(frozen=True)
class ModelCall:
    call_id: str
    model: str
    text: str
    usage: Usage
    start_us: int
    end_us: int
    first_token_us: int | None
    stop_reason: str | None
    tool_call_ids: tuple[str, ...]
    parent_tool_id: str | None = None
    open: bool = False


@dataclass(frozen=True)
class RunRecord:
    provider: Provider
    model: str
    cli_version: str
    session_id: str
    prompt: str
    final_text: str
    error: str | None
    started_us: int
    ended_us: int
    model_calls: tuple[ModelCall, ...]
    tool_calls: tuple[ToolCall, ...]
    cost_usd: Decimal | None
    unmapped: tuple[str, ...] = ()
    stopped: str | None = None  # The signal that ended the process: its root stays open.

    @property
    def usage(self) -> Usage:
        return _summed(call.usage for call in self.model_calls)

    @property
    def top_usage(self) -> Usage:
        """Calls of the agent itself: what a CLI's own totals cover, sub-agents left out."""
        return _summed(call.usage for call in self.model_calls if call.parent_tool_id is None)


def _summed(usages: Iterable[Usage]) -> Usage:
    calls = list(usages)
    reasoning = [usage.reasoning for usage in calls if usage.reasoning is not None]
    return Usage(
        sum(usage.prompt_total for usage in calls),
        sum(usage.cache_read for usage in calls),
        sum(usage.cache_creation for usage in calls),
        sum(usage.output for usage in calls),
        sum(reasoning) if reasoning else None,
    )


def to_json(record: RunRecord) -> dict[str, Any]:
    value = asdict(record)
    value["cost_usd"] = None if record.cost_usd is None else str(record.cost_usd)
    return value


def from_json(value: dict[str, Any]) -> RunRecord:
    """Rebuild a run so its traces can be sent again without another model call."""
    calls = tuple(
        ModelCall(
            **{
                **call,
                "usage": Usage(**call["usage"]),
                "tool_call_ids": tuple(call["tool_call_ids"]),
            }
        )
        for call in value["model_calls"]
    )
    cost = value["cost_usd"]
    return RunRecord(
        **{
            **value,
            "model_calls": calls,
            "tool_calls": tuple(ToolCall(**tool) for tool in value["tool_calls"]),
            "cost_usd": None if cost is None else Decimal(cost),
            "unmapped": tuple(value["unmapped"]),
        }
    )


@dataclass(frozen=True)
class Completed:
    """A finished run with what ground truth needs: raw lines and the sandbox before and after."""

    record: RunRecord
    lines: tuple[str, ...]
    sandbox: Path
    before: dict[str, str]
    directory: Path
    earlier_cost: Decimal = Decimal(0)  # What the session had cost before this turn.
    earlier: tuple[int, int, int, int] = (0, 0, 0, 0)  # Codex: session totals before this turn.
