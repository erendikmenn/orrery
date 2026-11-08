"""Ground truth per run, from the CLI's own totals and the sandbox, never from orrery.

The totals here are read straight from the raw stream, not from the per-call
parse the adapters use, so a parser bug shows up as a disagreement.
"""

import hashlib
import json
import re
from collections import Counter
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from typing import Any

from . import sandbox
from .scenario import Scenario
from .transcript import RunRecord, events_of

TOOL_ITEMS = ("command_execution", "file_change", "mcp_tool_call", "collab_tool_call")
# The arguments that say where a tool goes. What it writes into a file is data, not a place.
PLACE_ARGUMENTS = ("command", "file_path", "path", "pattern", "input", "changes", "notebook_path")
PATH = re.compile(r"""(?<![\w.$/:@*-])(?:~|\$HOME|\.\.|/)(?:/?[^\s'"`;|&<>()\\,]*)""")
# A lone slash before an operand is arithmetic in an inline script, not the root directory.
DIVISION = re.compile(r"\s+[\w(]")
# A shell's own plumbing, which reads nothing of anybody's: `/bin/zsh -lc`, `2>/dev/null`.
PLUMBING = re.compile(r"^(/bin/|/usr/bin/|/usr/local/bin/|/opt/homebrew/bin/|/dev/(null|std))")
BOX = re.compile(r"""[^\s'"`;|&<>()\\,]*/target/real-llm/sandbox/run-[^/\s'"`;|&<>()\\,]+""")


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


def claude_totals(lines: tuple[str, ...], earlier_cost: Decimal = Decimal(0)) -> CliTotals | None:
    """The stream's own totals, or None for a process killed before it reported any.

    Each `result` covers its own part of a turn, so they add up. The cost adds up by
    itself over a session, and the last figure holds what came before.
    """
    events = events_of(lines)
    results = [event for event in events if event.get("type") == "result"]
    if not results:
        return None
    result = results[-1]
    prompt = cached = created = output = turns = 0
    for item in results:
        usage = item["usage"]
        cached += int(usage.get("cache_read_input_tokens", 0))
        created += int(usage.get("cache_creation_input_tokens", 0))
        prompt += int(usage["input_tokens"])
        output += int(usage["output_tokens"])
        turns += int(item["num_turns"])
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
        turns,
        len(tool_ids),
        len(errors),
        prompt + cached + created,
        cached,
        created,
        output,
        Decimal(str(result["total_cost_usd"])) - earlier_cost,
        bool(result.get("is_error")),
    )


def codex_usage(lines: tuple[str, ...]) -> tuple[int, int, int, int]:
    """Prompt, cached, written and output tokens that a stream's turn.completed events state."""
    totals = codex_totals(lines)
    return (
        totals.prompt_tokens,
        totals.cache_read_tokens,
        totals.cache_creation_tokens,
        totals.output_tokens,
    )


def codex_totals(
    lines: tuple[str, ...], earlier: tuple[int, int, int, int] = (0, 0, 0, 0)
) -> CliTotals:
    """A stream's totals. `earlier` is what a resumed session had already reported."""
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
            elif item["type"] in TOOL_ITEMS:
                tools += 1
                errors += item.get("status") != "completed" or item.get("exit_code", 0) != 0
    return CliTotals(
        final,
        turns,
        tools,
        errors,
        prompt - earlier[0],
        cached - earlier[1],
        written - earlier[2],
        output - earlier[3],
        None,
        failed,
    )


def named_paths(arguments: dict[str, Any]) -> list[str]:
    """Every path a tool call's arguments name, as it was written."""
    found: list[str] = []
    for key in PLACE_ARGUMENTS:
        if key in arguments:
            value = arguments[key]
            text = value if isinstance(value, str) else json.dumps(value)
            found += [
                match.group(0)
                for match in PATH.finditer(text)
                if not (match.group(0) == "/" and DIVISION.match(text, match.end()))
            ]
    return found


def paths_outside(arguments: dict[str, Any], box: str) -> list[str]:
    """What a tool call named outside its sandbox. Naming is enough: it may have been refused."""
    inside = (box, box + "/")
    return [
        path
        for path in named_paths(arguments)
        if not (path == inside[0] or path.startswith(inside[1]) or PLUMBING.match(path))
    ]


def outside_sandbox(run: RunRecord, box: Path) -> list[str]:
    """Tool calls that named a path outside the sandbox, whatever became of them."""
    return [tool.call_id for tool in run.tool_calls if paths_outside(tool.arguments, str(box))]


def box_of(run: RunRecord) -> str:
    """A stored run's sandbox: the one its tools name most. A run that names none has no path."""
    named = Counter(
        match
        for tool in run.tool_calls
        for path in named_paths(tool.arguments)
        for match in BOX.findall(path)
    )
    return named.most_common(1)[0][0] if named else "\0"


def parsed_totals(run: RunRecord) -> CliTotals:
    """What a killed run leaves: the per-call parse, since no totals were ever reported."""
    usage = run.usage
    return CliTotals(
        run.final_text,
        len([call for call in run.model_calls if call.parent_tool_id is None]),
        len(run.tool_calls),
        sum(tool.is_error for tool in run.tool_calls),
        usage.prompt_total,
        usage.cache_read,
        usage.cache_creation,
        usage.output,
        run.cost_usd,
        False,
    )


def record(
    run: RunRecord,
    totals: CliTotals | None,
    before: dict[str, str],
    box: Path,
) -> dict[str, Any]:
    """One JSON object per run. A parser disagreement is listed, not smoothed over.

    A CLI's totals leave its sub-agents out, so they are checked against the agent's own
    calls, and the token facts then add what the sub-agents' calls reported.
    """
    source = "cli" if totals is not None and run.stopped is None else "parser"
    totals = parsed_totals(run) if totals is None or run.stopped is not None else totals
    after = sandbox.manifest(box)
    usage = run.top_usage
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
    nested = run.usage
    extra = {
        "prompt_tokens": nested.prompt_total - usage.prompt_total,
        "cache_read_tokens": nested.cache_read - usage.cache_read,
        "cache_creation_tokens": nested.cache_creation - usage.cache_creation,
        "output_tokens": nested.output - usage.output,
    }
    with_nested = {name: value + extra[name] for name, value in reported.items()}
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
            **with_nested,
            "total_tokens": with_nested["prompt_tokens"] + with_nested["output_tokens"],
            "reasoning_tokens": nested.reasoning,
        },
        "sub_agent_tokens": extra,
        "totals_source": source,
        "stopped": run.stopped,
        "cost_usd": None if totals.cost_usd is None else str(totals.cost_usd),
        "is_error": totals.is_error,
        "duration_us": run.ended_us - run.started_us,
        "files_changed": sandbox.changes(before, after),
        "sandbox_after": after,
        "parser_disagreements": disagreements,
        "tool_calls_outside_sandbox": outside_sandbox(run, box),
        "unmapped_events": list(run.unmapped),
    }


def outcome(scenario: Scenario, run: RunRecord, box: Path) -> dict[str, Any]:
    """Did the work come out as the scenario says? Read from the sandbox and the answer only."""
    misses: list[str] = []
    text = run.final_text.casefold()
    misses += [
        f"answer lacks {word!r}" for word in scenario.answer_has if word.casefold() not in text
    ]
    misses += [f"answer has {word!r}" for word in scenario.answer_lacks if word.casefold() in text]
    for name, word in scenario.file_has.items():
        path = box / name
        if not path.is_file() or word not in path.read_text(encoding="utf-8", errors="replace"):
            misses.append(f"{name} lacks {word!r}")
    for name, word in scenario.file_lacks.items():
        path = box / name
        if path.is_file() and word in path.read_text(encoding="utf-8", errors="replace"):
            misses.append(f"{name} has {word!r}")
    if not scenario.asserts:
        return {"as_expected": None, "misses": [], "not_asserted": True}
    return {"as_expected": not misses, "misses": misses}
