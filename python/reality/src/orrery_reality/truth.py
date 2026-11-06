"""Ground truth per run, from the CLI's own totals and the sandbox, never from orrery.

The totals here are read straight from the raw stream, not from the per-call
parse the adapters use, so a parser bug shows up as a disagreement.
"""

import hashlib
import json
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from typing import Any

from . import sandbox
from .budget import ROOT
from .transcript import RunRecord, events_of


def sha256(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


@dataclass(frozen=True)
class CliTotals:
    final_text: str
    turns: int
    tool_calls: int
    tool_errors: int
    prompt_tokens: int
    cache_read_tokens: int
    cache_creation_tokens: int
    output_tokens: int
    cost_usd: Decimal | None
    is_error: bool


def claude_totals(lines: tuple[str, ...]) -> CliTotals:
    events = events_of(lines)
    result = next(event for event in reversed(events) if event.get("type") == "result")
    usage = result["usage"]
    cached = int(usage.get("cache_read_input_tokens", 0))
    created = int(usage.get("cache_creation_input_tokens", 0))
    tool_ids: set[str] = set()
    errors: set[str] = set()
    for event in events:
        if event.get("type") == "assistant":
            tool_ids.update(
                block["id"]
                for block in event["message"]["content"]
                if block.get("type") == "tool_use"
            )
        elif event.get("type") == "user" and isinstance(event["message"].get("content"), list):
            errors.update(
                block["tool_use_id"]
                for block in event["message"]["content"]
                if isinstance(block, dict)
                and block.get("type") == "tool_result"
                and block.get("is_error")
            )
    return CliTotals(
        str(result.get("result") or ""),
        int(result["num_turns"]),
        len(tool_ids),
        len(errors),
        int(usage["input_tokens"]) + cached + created,
        cached,
        created,
        int(usage["output_tokens"]),
        Decimal(str(result["total_cost_usd"])),
        bool(result.get("is_error")),
    )


def codex_totals(lines: tuple[str, ...]) -> CliTotals:
    events = events_of(lines)
    prompt = cached = written = output = turns = tools = errors = 0
    final = ""
    failed = False
    for event in events:
        kind = event.get("type")
        if kind == "turn.completed":
            usage = event["usage"]
            turns += 1
            prompt += int(usage["input_tokens"])
            cached += int(usage.get("cached_input_tokens", 0))
            written += int(usage.get("cache_write_input_tokens", 0))
            output += int(usage["output_tokens"])
        elif kind in ("turn.failed", "error"):
            failed = True
        elif kind == "item.completed":
            item = event["item"]
            if item["type"] == "agent_message":
                final = str(item.get("text", ""))
            elif item["type"] in ("command_execution", "file_change", "mcp_tool_call"):
                tools += 1
                errors += item.get("status") != "completed" or item.get("exit_code", 0) != 0
    return CliTotals(final, turns, tools, errors, prompt, cached, written, output, None, failed)


def outside_sandbox(run: RunRecord, box: Path) -> list[str]:
    """Tool calls that named this repository outside the sandbox, whatever became of them."""
    root, inside = str(ROOT), str(box)
    named = []
    for tool in run.tool_calls:
        text = json.dumps(tool.arguments, ensure_ascii=False).replace(inside, "")
        if root in text:
            named.append(tool.call_id)
    return named


def record(
    run: RunRecord,
    totals: CliTotals,
    before: dict[str, str],
    box: Path,
) -> dict[str, Any]:
    """One JSON object per run. A parser disagreement is listed, not smoothed over."""
    after = sandbox.manifest(box)
    usage = run.usage
    reported = {
        "prompt_tokens": totals.prompt_tokens,
        "cache_read_tokens": totals.cache_read_tokens,
        "cache_creation_tokens": totals.cache_creation_tokens,
        "output_tokens": totals.output_tokens,
    }
    parsed = {
        "prompt_tokens": usage.prompt_total,
        "cache_read_tokens": usage.cache_read,
        "cache_creation_tokens": usage.cache_creation,
        "output_tokens": usage.output,
    }
    disagreements = [
        f"{name}: stream totals {value}, per-call sum {parsed[name]}"
        for name, value in reported.items()
        if parsed[name] != value
    ]
    if len(run.tool_calls) < totals.tool_calls:
        disagreements.append(f"tool calls: {totals.tool_calls} in stream, {len(run.tool_calls)}")
    if run.final_text != totals.final_text:
        disagreements.append("final text differs between stream and parser")
    return {
        "provider": run.provider,
        "model": run.model,
        "cli_version": run.cli_version,
        "final_text_sha256": sha256(totals.final_text),
        "final_text_bytes": len(totals.final_text.encode()),
        "turns": totals.turns,
        "model_calls": len(run.model_calls),
        "tool_calls": totals.tool_calls,
        "tool_errors": totals.tool_errors,
        "tokens": {
            **reported,
            "total_tokens": totals.prompt_tokens + totals.output_tokens,
            "reasoning_tokens": usage.reasoning,
        },
        "cost_usd": None if totals.cost_usd is None else str(totals.cost_usd),
        "is_error": totals.is_error,
        "duration_us": run.ended_us - run.started_us,
        "files_changed": sandbox.changes(before, after),
        "sandbox_after": after,
        "parser_disagreements": disagreements,
        "tool_calls_outside_sandbox": outside_sandbox(run, box),
        "unmapped_events": list(run.unmapped),
    }
