"""The real Codex CLI on the user's ChatGPT plan, read from its --json events.

Observed on 0.166.0-alpha.6: --json carries no model name and no per-response
usage, so the session rollout, which the CLI writes anyway, is read for both.
Only the named fields are taken from it. The rollout also holds account ids
and the full instructions, so it is never copied.
"""

import json
import subprocess
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Any

from . import sandbox
from .budget import CODEX_SESSIONS, STATE, Budget, Reservation
from .process import Finished, child_environment, run_streaming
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

CODEX = "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"
KNOWN_EVENTS = {
    "thread.started",
    "turn.started",
    "turn.completed",
    "turn.failed",
    "item.started",
    "item.updated",
    "item.completed",
    "error",
}
TOOL_ITEMS = {"command_execution", "file_change", "mcp_tool_call", "web_search"}
TEXT_ITEMS = {"agent_message", "reasoning", "todo_list"}


def version() -> str:
    done = subprocess.run([CODEX, "--version"], capture_output=True, text=True, timeout=30)
    return done.stdout.strip().removeprefix("codex-cli ")


def _toml_string(value: str) -> str:
    return json.dumps(value)


def otel_overrides(native: NativeOtlp) -> list[str]:
    """Native span export through -c, so ~/.codex/config.toml is left untouched."""
    headers = ",".join(
        f"{_toml_string(name)}={_toml_string(value)}" for name, value in native.headers.items()
    )
    exporter = (
        "otel.trace_exporter={otlp-http={"
        f'endpoint={_toml_string(native.endpoint)},protocol="binary",headers={{{headers}}}'
        "}}"
    )
    return ["-c", 'otel.environment="reality"', "-c", "otel.log_user_prompt=true", "-c", exporter]


def arguments(
    model: str,
    scenario: Scenario,
    box: Path,
    native: NativeOtlp | None,
    schema_path: Path | None = None,
) -> list[str]:
    argv = [
        CODEX,
        "exec",
        "--json",
        "--model",
        model,
        "--skip-git-repo-check",
        "--disable",
        "plugins",
        "--disable",
        "skill_search",
        "-c",
        "model_reasoning_effort=low",
        "--sandbox",
        "workspace-write" if scenario.writes else "read-only",
        "-C",
        str(box),
    ]
    if scenario.system is not None:
        argv += ["-c", f"developer_instructions={_toml_string(scenario.system)}"]
    if schema_path is not None:
        argv += ["--output-schema", str(schema_path)]
    if native is not None:
        argv += otel_overrides(native)
    return [*argv, "-"]


@dataclass
class Rollout:
    """The few rollout fields a run needs, in file order."""

    models: set[str] = field(default_factory=set)
    responses: list[dict[str, Any]] = field(default_factory=list)
    started_us: int | None = None
    first_token_ms: int | None = None
    used_percent: float | None = None


def _time_us(value: str) -> int:
    return int(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() * 1_000_000)


def read_rollout(thread_id: str, sessions: Path = CODEX_SESSIONS) -> Rollout:
    paths = list(sessions.rglob(f"rollout-*{thread_id}.jsonl"))
    if len(paths) != 1:
        raise RunRejected(f"expected one rollout for the thread, found {len(paths)}")
    rollout = Rollout()
    texts: list[str] = []
    boundary: int | None = None
    with paths[0].open(encoding="utf-8", errors="replace") as lines:
        for line in lines:
            value = json.loads(line)
            kind, payload = value.get("type"), value.get("payload")
            if not isinstance(payload, dict):
                continue
            inner = payload.get("type")
            stamp = _time_us(value["timestamp"]) if "timestamp" in value else None
            if kind == "turn_context":
                rollout.models.add(str(payload.get("model")))
            elif kind == "event_msg" and inner == "task_started":
                rollout.started_us = boundary = stamp
            elif kind == "event_msg" and inner == "task_complete":
                rollout.first_token_ms = payload.get("time_to_first_token_ms")
            elif kind == "event_msg" and inner == "token_count":
                primary = (payload.get("rate_limits") or {}).get("primary") or {}
                rollout.used_percent = primary.get("used_percent", rollout.used_percent)
            elif kind == "response_item" and inner == "message":
                if payload.get("role") == "assistant":
                    texts.extend(
                        block.get("text", "")
                        for block in payload.get("content") or []
                        if isinstance(block, dict)
                    )
            elif kind == "response_item" and inner in (
                "custom_tool_call_output",
                "function_call_output",
            ):
                boundary = stamp
            elif kind == "token_usage_record":
                rollout.responses.append(
                    {
                        "id": payload.get("response_id"),
                        "usage": payload.get("usage") or {},
                        "start": boundary,
                        "end": stamp,
                        "text": "".join(texts),
                    }
                )
                texts = []
                boundary = stamp
    return rollout


def check_session(rollout: Rollout, model: str) -> None:
    """Fail a run unless every turn of the session used exactly the requested model."""
    if rollout.models != {model}:
        raise RunRejected(f"session models {sorted(rollout.models)} differ from {model!r}")


def _usage(raw: dict[str, Any]) -> Usage:
    return Usage(
        int(raw["input_tokens"]),
        int(raw.get("cached_input_tokens", 0)),
        int(raw.get("cache_write_input_tokens", 0)),
        int(raw["output_tokens"]),
        raw.get("reasoning_output_tokens"),
    )


def _tool(item: dict[str, Any], start_us: int, end_us: int) -> ToolCall:
    kind = str(item["type"])
    if kind == "command_execution":
        return ToolCall(
            str(item["id"]),
            "shell",
            {"command": item.get("command")},
            str(item.get("aggregated_output", "")),
            item.get("exit_code") != 0 or item.get("status") != "completed",
            start_us,
            end_us,
        )
    body = {key: value for key, value in item.items() if key not in ("id", "type", "status")}
    return ToolCall(
        str(item["id"]),
        kind,
        body,
        json.dumps(body, sort_keys=True),
        item.get("status") not in (None, "completed"),
        start_us,
        end_us,
    )


def parse(
    finished: Finished, rollout: Rollout, prompt: str, cli_version: str, model: str
) -> RunRecord:
    """Tools come from the --json stream and model calls from the rollout's usage records."""
    arrivals = [line.at_us for line in finished.lines if line.text.strip()]
    events = events_of(tuple(line.text for line in finished.lines))
    thread = ""
    started: dict[str, int] = {}
    tools: list[ToolCall] = []
    messages: list[str] = []
    errors: list[str] = []
    unmapped: set[str] = set()
    for at_us, event in zip(arrivals, events, strict=True):
        kind = event.get("type")
        if kind not in KNOWN_EVENTS:
            unmapped.add(str(kind))
        elif kind == "thread.started":
            thread = str(event["thread_id"])
        elif kind == "turn.failed":
            errors.append(str((event.get("error") or {}).get("message", "turn failed")))
        elif kind == "error":
            errors.append(str(event.get("message", "error")))
        elif kind == "item.started":
            started[str(event["item"]["id"])] = at_us
        elif kind == "item.completed":
            item = event["item"]
            if item["type"] in TOOL_ITEMS:
                tools.append(_tool(item, started.get(str(item["id"]), at_us), at_us))
            elif item["type"] == "agent_message":
                messages.append(str(item.get("text", "")))
            elif item["type"] == "error":
                errors.append(str(item.get("message", "error")))
            elif item["type"] not in TEXT_ITEMS:
                unmapped.add(f"item/{item['type']}")
    calls = []
    for index, response in enumerate(rollout.responses):
        first = None
        if index == 0 and rollout.first_token_ms is not None and rollout.started_us is not None:
            first = rollout.started_us + rollout.first_token_ms * 1000
        calls.append(
            ModelCall(
                str(response["id"]),
                model,
                str(response["text"]),
                _usage(response["usage"]),
                int(response["start"] or finished.started_us),
                int(response["end"] or finished.ended_us),
                first,
                None,
                (),
            )
        )
    return RunRecord(
        "codex",
        model,
        cli_version,
        thread,
        prompt,
        messages[-1] if messages else "",
        "; ".join(errors) if errors else None,
        finished.started_us,
        finished.ended_us,
        tuple(calls),
        tuple(tools),
        None,
        tuple(sorted(unmapped)),
    )


def thread_of(events: list[dict[str, Any]]) -> str:
    for event in events:
        if event.get("type") == "thread.started":
            return str(event["thread_id"])
    raise RunRejected("stream has no thread.started event")


def execute(
    model: str,
    scenario: Scenario,
    run_id: str,
    *,
    budget: Budget | None = None,
    native: NativeOtlp | None = None,
    timeout_s: float = 300,
    state: Path = STATE,
    sessions: Path = CODEX_SESSIONS,
) -> Completed:
    """Reserve, run in a fresh sandbox, check the session model, then return the parsed run."""
    guard = budget or Budget(state, sessions)
    cli_version = version()
    box = sandbox.create(scenario.files, state / "sandbox")
    before = sandbox.manifest(box)
    directory = state / "runs" / run_id
    directory.mkdir(parents=True)  # An existing run directory is evidence: never reuse it.
    schema_path = None
    if scenario.output_schema is not None:
        schema_path = directory / "output-schema.json"
        schema_path.write_text(json.dumps(scenario.output_schema), encoding="utf-8")
    reservation: Reservation = guard.reserve(model, run_id)
    status = "error"
    try:
        finished = run_streaming(
            arguments(model, scenario, box, native, schema_path),
            cwd=box,
            env=child_environment(),
            stdin_text=scenario.prompt,
            timeout_s=timeout_s,
            raw_path=directory / "stream.jsonl",
        )
        (directory / "stderr.txt").write_text(finished.stderr, encoding="utf-8")
        status = "timeout" if finished.timed_out else f"rc={finished.returncode}"
        lines = tuple(line.text for line in finished.lines)
        thread = thread_of(events_of(lines))
        rollout = read_rollout(thread, sessions)
        check_session(rollout, model)
        record = parse(finished, rollout, scenario.prompt, cli_version, model)
        return Completed(record, lines, box, before, directory)
    finally:
        guard.finish(reservation, status)
