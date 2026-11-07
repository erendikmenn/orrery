"""The real claude CLI on the user's subscription, read from its stream-json events.

Observed on 2.1.291: `--include-partial-messages` is required for token counts.
The `assistant` events carry the usage of message_start, whose output count is
a start-of-stream placeholder; only `message_delta` holds the final one, and
only those sums equal the `result` event's totals.

CLAUDE.md discovery walks up out of the sandbox into this repository, and the
files it finds are exempt from the read permission check. Both memory switches
below keep a run from seeing them.
"""

import json
import re
import shutil
import subprocess
from dataclasses import replace
from decimal import Decimal
from pathlib import Path
from typing import Any

from . import sandbox
from .budget import HAIKU, STATE, Budget, Reservation
from .process import Finished, Line, child_environment, kill_plan, run_streaming
from .scenario import Scenario
from .transcript import (
    Completed,
    ModelCall,
    NativeOtlp,
    RunRecord,
    RunRejected,
    ToolCall,
    Usage,
    events_of,
)

SYSTEM_PROMPT = "You are a careful coding assistant working in the current directory."
ISOLATION = {"CLAUDE_CODE_DISABLE_CLAUDE_MDS": "1", "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1"}
KNOWN_SYSTEM = {
    "init",
    "status",
    "thinking_tokens",
    "permission_denied",
    "api_retry",
    "background_tasks_changed",
    "task_started",
    "task_progress",
    "task_updated",
    "task_notification",
}
KNOWN_TYPES = {"system", "assistant", "user", "stream_event", "rate_limit_event", "result"}
LIMIT_TEXT = re.compile(
    r"(rate|usage|session|weekly)[ _-]?limit|limit reached|hit your limit|out of extra usage",
    re.IGNORECASE,
)


def version() -> str:
    binary = shutil.which("claude")
    if binary is None:
        raise RunRejected("claude CLI is not on PATH")
    done = subprocess.run([binary, "--version"], capture_output=True, text=True, timeout=30)
    return done.stdout.strip().split(" ")[0]


def arguments(scenario: Scenario) -> list[str]:
    """Explicit tools and path-scoped allow rules; permissions are never bypassed."""
    argv = [
        "claude",
        "-p",
        "--model",
        HAIKU,
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--strict-mcp-config",
        "--setting-sources",
        "project",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt",
        scenario.system or SYSTEM_PROMPT,
        "--tools",
        ",".join(scenario.tools),
        "--max-turns",
        str(scenario.max_turns),
    ]
    allowed = [f"{tool}(./**)" for tool in scenario.tools if tool in ("Edit", "Write")]
    allowed = [*(allowed if scenario.writes else []), *scenario.allow]
    if allowed:
        argv += ["--allowedTools", *allowed]
    if scenario.turns:
        argv += ["--input-format", "stream-json"]
    if scenario.output_schema is not None:
        argv += ["--json-schema", json.dumps(scenario.output_schema)]
    return argv


def environment(native: NativeOtlp | None) -> dict[str, str]:
    extra = dict(ISOLATION)
    extra["CLAUDE_CODE_SUBAGENT_MODEL"] = HAIKU  # No other model, sub-agents included.
    if native is not None:
        extra.update(
            {
                "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
                "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA": "1",
                "OTEL_TRACES_EXPORTER": "otlp",
                "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL": "http/protobuf",
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT": native.endpoint,
                "OTEL_EXPORTER_OTLP_TRACES_HEADERS": ",".join(
                    f"{name}={value}" for name, value in native.headers.items()
                ),
                "OTEL_TRACES_EXPORT_INTERVAL": "500",
                "OTEL_LOG_USER_PROMPTS": "1",
                "OTEL_LOG_TOOL_DETAILS": "1",
                "OTEL_LOG_TOOL_CONTENT": "1",
                **native.environment,
            }
        )
    return child_environment(extra)


def check_stream(events: list[dict[str, Any]], model: str = HAIKU) -> None:
    """Fail a run that did not use the subscription and exactly the requested model."""
    init = next((e for e in events if e.get("type") == "system" and e.get("subtype") == "init"), {})
    if init.get("apiKeySource") != "none":
        raise RunRejected(f"init apiKeySource is {init.get('apiKeySource')!r}, not 'none'")
    if init.get("model") != model:
        raise RunRejected(f"init model is {init.get('model')!r}, not {model!r}")
    for event in events:
        if event.get("type") == "assistant":
            used = event["message"].get("model")
            if used != model:
                raise RunRejected(f"assistant message from model {used!r}")
        elif event.get("type") == "result":
            extra = set(event.get("modelUsage") or {}) - {model}
            if extra:
                raise RunRejected(f"result reports other models: {sorted(extra)}")


def plain_limit(lines: tuple[str, ...]) -> str | None:
    """A limit printed as plain text, which is no event: it must be seen before decoding."""
    for line in lines:
        try:
            json.loads(line)
        except ValueError:
            if LIMIT_TEXT.search(line):
                return "stdout names a limit"
    return None


def limit_message(events: list[dict[str, Any]], stderr: str) -> str | None:
    """Any rate-limit or usage-limit message stops Claude for this whole workflow.

    So does paid overage, which needs no limit to be reached and would bill the user.
    """
    for event in events:
        if event.get("type") == "rate_limit_event":
            info = event.get("rate_limit_info") or {}
            if info.get("status") != "allowed":
                return f"rate_limit_event status {info.get('status')!r}"
            if info.get("isUsingOverage"):
                return "rate_limit_event is using paid overage"
        elif event.get("type") == "result":
            if event.get("api_error_status") == 429:
                return "result api_error_status 429"
            result = event.get("result")
            if event.get("is_error") and isinstance(result, str) and LIMIT_TEXT.search(result):
                return "result error names a limit"
        elif event.get("type") == "system" and event.get("subtype") == "api_retry":
            if event.get("error_status") == 429:
                return "api_retry with status 429"
    return "stderr names a limit" if LIMIT_TEXT.search(stderr) else None


def _tool_output(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(
            str(block.get("text", json.dumps(block))) if isinstance(block, dict) else str(block)
            for block in content
        )
    return json.dumps(content)


def _usage(raw: dict[str, Any]) -> Usage:
    cached, created = (
        raw.get("cache_read_input_tokens", 0),
        raw.get("cache_creation_input_tokens", 0),
    )
    details = raw.get("output_tokens_details") or {}
    return Usage(
        int(raw.get("input_tokens", 0)) + int(cached) + int(created),
        int(cached),
        int(created),
        int(raw.get("output_tokens", 0)),
        details.get("thinking_tokens"),
    )


def parse(
    finished: Finished,
    prompt: str,
    cli_version: str,
    model: str = HAIKU,
    earlier_cost: Decimal = Decimal(0),
) -> RunRecord:
    """Group the per-block assistant events into model calls and pair tools with results.

    `total_cost_usd` adds up over a session, so a later turn's cost is what it added. A
    process that was killed has no `result`, and whatever had not ended stays open.
    """
    arrivals = [line.at_us for line in finished.lines if line.text.strip()]
    events = events_of(tuple(line.text for line in finished.lines))
    messages: dict[str, dict[str, Any]] = {}
    tools: dict[str, dict[str, Any]] = {}
    current: dict[str, Any] | None = None
    unmapped: set[str] = set()
    result: dict[str, Any] = {}
    for at_us, event in zip(arrivals, events, strict=True):
        kind = event.get("type")
        if kind not in KNOWN_TYPES:
            unmapped.add(str(kind))
        elif kind == "system" and event.get("subtype") not in KNOWN_SYSTEM:
            unmapped.add(f"system/{event.get('subtype')}")
        elif kind == "stream_event":
            stream = event["event"]
            if stream["type"] == "message_start":
                ttft_us = int(event.get("ttft_ms") or 0) * 1000
                current = messages.setdefault(stream["message"]["id"], _message())
                current.update({"first": at_us, "start": at_us - ttft_us})
                current.setdefault("fallback", stream["message"].get("usage"))
            elif stream["type"] == "message_delta" and current is not None:
                current["usage"] = stream["usage"]
                current["stop"] = (stream.get("delta") or {}).get("stop_reason")
            elif stream["type"] == "message_stop" and current is not None:
                current["end"] = at_us
        elif kind == "assistant":
            body = event["message"]
            message = messages.setdefault(body["id"], _message())
            message.setdefault("fallback", body.get("usage"))
            message.setdefault("seen", at_us)
            message["last"] = at_us
            message["parent"] = event.get("parent_tool_use_id")
            for block in body["content"]:
                if block.get("type") == "text":
                    message["text"].append(block["text"])
                elif block.get("type") == "tool_use":
                    message["tools"].append(block["id"])
                    tools[block["id"]] = {
                        "name": block["name"],
                        "input": block.get("input") or {},
                        "start": at_us,
                        "parent": event.get("parent_tool_use_id"),
                    }
                elif block.get("type") != "thinking":
                    unmapped.add(f"assistant/{block.get('type')}")
        elif kind == "user":
            content = event["message"].get("content")
            for block in content if isinstance(content, list) else []:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    tool = tools.get(block["tool_use_id"])
                    if tool is not None:
                        tool.update(
                            {
                                "output": _tool_output(block.get("content")),
                                "error": bool(block.get("is_error")),
                                "end": at_us,
                            }
                        )
        elif kind == "result":
            result = event
    if not result and finished.killed is None:
        raise RunRejected("stream has no result event")
    init = next(e for e in events if e.get("subtype") == "init")
    calls = tuple(
        ModelCall(
            message_id,
            model,
            "".join(message["text"]),
            _usage(message.get("usage") or message.get("fallback") or {}),
            message.get("start", message.get("seen", finished.started_us)),
            message.get("end", message.get("last", finished.ended_us)),
            message.get("first"),
            message.get("stop"),
            tuple(message["tools"]),
            message.get("parent"),
            "end" not in message and message.get("parent") is None and not result,
        )
        for message_id, message in messages.items()
    )
    tool_calls = tuple(
        ToolCall(
            tool_id,
            tool["name"],
            tool["input"],
            tool.get("output", ""),
            tool.get("error", "end" not in tool and bool(result)),
            tool["start"],
            tool.get("end", finished.ended_us),
            tool.get("parent"),
            "end" not in tool and not result,
        )
        for tool_id, tool in tools.items()
    )
    final = result.get("result")
    failed = bool(result.get("is_error"))
    cost = Decimal(str(result["total_cost_usd"])) - earlier_cost if result else None
    return RunRecord(
        "claude",
        model,
        cli_version,
        str(init["session_id"]),
        prompt,
        final if isinstance(final, str) else "",
        (str(final or result.get("subtype")) if failed else None),
        finished.started_us,
        finished.ended_us,
        calls,
        tool_calls,
        cost,
        tuple(sorted(unmapped)),
        finished.killed if not result else None,
    )


def _message() -> dict[str, Any]:
    return {"text": [], "tools": []}


def stdin_of(scenario: Scenario) -> tuple[str, tuple[str, ...]]:
    """The prompt, or one stream-json user message per turn, each sent when its turn comes."""
    if not scenario.turns:
        return scenario.prompt, ()
    first, *later = (
        json.dumps({"type": "user", "message": {"role": "user", "content": prompt}}) + "\n"
        for prompt in (scenario.prompt, *scenario.turns)
    )
    return first, tuple(later)


def turn_slices(lines: tuple[Line, ...], turns: int) -> list[tuple[Line, ...]]:
    """One slice of the stream per user message.

    A turn ends with its `result`. A sub-agent's notification adds a result with an
    `origin` to the same turn, so those stay with the turn before them.
    """
    closed: list[int] = []
    for index, line in enumerate(lines):
        if not line.text.strip():
            continue
        event = json.loads(line.text)
        if event.get("type") == "result":
            if "origin" not in event:
                closed.append(index)
            elif closed and closed[-1] == index - 1:
                closed[-1] = index
    ends = [*closed[: turns - 1], len(lines) - 1]
    slices, start = [], 0
    for end in ends:
        slices.append(lines[start : end + 1])
        start = end + 1
    return slices


def records(
    finished: Finished, scenario: Scenario, cli_version: str
) -> list[tuple[RunRecord, tuple[str, ...], Decimal]]:
    """A session's turns, each with its own lines and with what the session cost before it."""
    prompts = (scenario.prompt, *scenario.turns)
    parts: list[tuple[RunRecord, tuple[str, ...], Decimal]] = []
    spent = Decimal(0)
    pieces = turn_slices(finished.lines, len(prompts)) if scenario.turns else [finished.lines]
    for prompt, piece in zip(prompts, pieces, strict=False):
        part = finished
        if scenario.turns:
            part = replace(
                finished, lines=piece, started_us=piece[0].at_us, ended_us=piece[-1].at_us
            )
        record = parse(part, prompt, cli_version, earlier_cost=spent)
        parts.append((record, tuple(line.text for line in piece), spent))
        spent += record.cost_usd or Decimal(0)
    return parts


def execute(
    scenario: Scenario,
    run_id: str,
    *,
    budget: Budget | None = None,
    native: NativeOtlp | None = None,
    timeout_s: float | None = None,
    state: Path = STATE,
) -> Completed:
    """A single run: the session's only turn."""
    return session(
        scenario, run_id, budget=budget, native=native, timeout_s=timeout_s, state=state
    )[0]


def session(
    scenario: Scenario,
    run_id: str,
    *,
    budget: Budget | None = None,
    native: NativeOtlp | None = None,
    timeout_s: float | None = None,
    state: Path = STATE,
) -> list[Completed]:
    """Reserve, run in a fresh sandbox, check the guards, then return one run per turn."""
    guard = budget or Budget(state)
    cli_version = version()
    box = sandbox.create(scenario.files, state / "sandbox")
    before = sandbox.manifest(box)
    directory = state / "runs" / run_id
    directory.mkdir(parents=True)  # An existing run directory is evidence: never reuse it.
    reservation: Reservation = guard.reserve(HAIKU, run_id)
    status = "error"
    first, later = stdin_of(scenario)
    try:
        finished = run_streaming(
            arguments(scenario),
            cwd=box,
            env=environment(native),
            stdin_text=first,
            later=later,
            timeout_s=timeout_s or scenario.timeout_s,
            raw_path=directory / "stream.jsonl",
            kill=kill_plan(scenario),
        )
        (directory / "stderr.txt").write_text(finished.stderr, encoding="utf-8")
        status = "timeout" if finished.timed_out else f"rc={finished.returncode}"
        lines = tuple(line.text for line in finished.lines)
        limited = plain_limit(lines) or limit_message(events_of(lines), finished.stderr)
        if limited is not None:
            guard.stop("claude", limited)
            raise RunRejected(limited)
        if not any(line.strip() for line in lines):
            raise RunRejected(f"the CLI exited with {status} before its stream started")
        check_stream(events_of(lines))
        return [
            Completed(record, part, box, before, directory, earlier)
            for record, part, earlier in records(finished, scenario, cli_version)
        ]
    finally:
        guard.finish(reservation, status)
