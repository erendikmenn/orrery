"""The real Codex CLI on the user's ChatGPT plan, read from its --json events.

The CLI is the one on PATH, and every run records its version. Observed from
0.166.0-alpha.6 to 0.167.0: --json carries no model name and no per-response
usage, so the session rollout, which the CLI writes anyway, is read for both.
Only the named fields are taken from it. The rollout also holds account ids
and the full instructions, so it is never copied.
"""

import json
import shutil
import subprocess
from dataclasses import dataclass, field, replace
from datetime import datetime
from pathlib import Path
from typing import Any

from . import sandbox, truth
from .budget import CODEX_SESSIONS, STATE, Budget, Reservation
from .process import Finished, child_environment, kill_plan, run_streaming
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

CODEX = "codex"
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
TOOL_ITEMS = {
    "command_execution",
    "file_change",
    "mcp_tool_call",
    "web_search",
    "collab_tool_call",
}
TEXT_ITEMS = {"agent_message", "reasoning", "todo_list"}
AGENT_TOOLS = {"spawn_agent", "wait_agent", "close_agent", "send_message", "followup_task"}
# From 0.167.0 a model's shell work runs inside this one tool, and --json does not carry it.
CODE_MODE_TOOL = "exec"
CODE_MODE_FAILED = "Script failed"
TRANSPORT_NOTICES = ("Reconnecting... ", "Falling back from WebSockets")


def version() -> str:
    """Refuses before anything is reserved: a run must say which CLI made it."""
    binary = shutil.which(CODEX)
    if binary is None:
        raise RunRejected("codex CLI is not on PATH")
    done = subprocess.run([binary, "--version"], capture_output=True, text=True, timeout=30)
    found = done.stdout.strip().removeprefix("codex-cli ")
    if done.returncode != 0 or not found:
        raise RunRejected("codex CLI reports no version")
    return found


def sandbox_refusal(box: Path) -> str | None:
    """Why Codex's own sandbox cannot start here, from a command run in it with no model.

    A run whose sandbox cannot start still exits 0: every shell call and write fails, and
    the model says so in a sentence. On Linux the sandbox is bubblewrap, which needs a
    network namespace it can configure, and Ubuntu's
    kernel.apparmor_restrict_unprivileged_userns denies that.
    """
    done = subprocess.run(
        [CODEX, "sandbox", "--", "true"],
        cwd=box,
        env=child_environment(),
        capture_output=True,
        text=True,
        timeout=30,
    )
    if done.returncode == 0:
        return None
    return (done.stderr.strip().splitlines() or [f"exit code {done.returncode}"])[0][:200]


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
    thread: str | None = None,
) -> list[str]:
    """A new session, or with `thread` the next turn of one, which takes its sandbox by config."""
    argv = [
        CODEX,
        "exec",
        *(["resume", thread] if thread else []),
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
    ]
    mode = "workspace-write" if scenario.writes else "read-only"
    argv += ["-c", f"sandbox_mode={_toml_string(mode)}"] if thread else ["--sandbox", mode]
    argv += [] if thread else ["-C", str(box)]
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
    tools: dict[str, dict[str, Any]] = field(default_factory=dict)


def _time_us(value: str) -> int:
    return int(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() * 1_000_000)


def read_rollout(thread_id: str, sessions: Path = CODEX_SESSIONS, killed: bool = False) -> Rollout:
    paths = list(sessions.rglob(f"rollout-*{thread_id}.jsonl"))
    if killed and not paths:
        return Rollout()  # Killed before the session was first written.
    if len(paths) != 1:
        raise RunRejected(f"expected one rollout for the thread, found {len(paths)}")
    rollout = Rollout()
    texts: list[str] = []
    boundary: int | None = None
    with paths[0].open(encoding="utf-8", errors="replace") as lines:
        for line in lines:
            try:
                value = json.loads(line)
            except ValueError:
                continue  # A killed process can leave half a line behind.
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
            elif kind == "response_item" and inner in ("custom_tool_call", "function_call"):
                if payload.get("name") not in AGENT_TOOLS:
                    rollout.tools[str(payload.get("call_id"))] = {
                        "id": payload.get("call_id"),
                        "name": payload.get("name"),
                        "input": payload.get("input") or payload.get("arguments"),
                        "start": stamp,
                    }
            elif kind == "response_item" and inner in (
                "custom_tool_call_output",
                "function_call_output",
            ):
                boundary = stamp
                tool = rollout.tools.get(str(payload.get("call_id")))
                if tool is not None:
                    tool.update({"output": payload.get("output"), "end": stamp})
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


def check_session(rollout: Rollout, model: str, killed: bool = False) -> None:
    """Fail a run unless every turn of the session used exactly the requested model.

    A process killed before its first turn was written has no model to show, only none
    that is wrong.
    """
    if rollout.models != {model} and not (killed and not rollout.models):
        raise RunRejected(f"session models {sorted(rollout.models)} differ from {model!r}")


def _usage(raw: dict[str, Any]) -> Usage:
    return Usage(
        int(raw["input_tokens"]),
        int(raw.get("cached_input_tokens", 0)),
        int(raw.get("cache_write_input_tokens", 0)),
        int(raw["output_tokens"]),
        raw.get("reasoning_output_tokens"),
    )


def _tool(item: dict[str, Any], start_us: int, end_us: int, open_: bool = False) -> ToolCall:
    kind = str(item["type"])
    if kind == "command_execution":
        return ToolCall(
            str(item["id"]),
            "shell",
            {"command": item.get("command")},
            str(item.get("aggregated_output", "")),
            not open_ and (item.get("exit_code") != 0 or item.get("status") != "completed"),
            start_us,
            end_us,
            None,
            open_,
        )
    body = {key: value for key, value in item.items() if key not in ("id", "type", "status")}
    return ToolCall(
        str(item["id"]),
        kind,
        body,
        json.dumps(body, sort_keys=True),
        not open_ and item.get("status") not in (None, "completed"),
        start_us,
        end_us,
        None,
        open_,
    )


def _output_text(output: Any) -> str:
    """A tool's output in a rollout: text, or blocks of it."""
    if isinstance(output, list):
        return "".join(str(block.get("text", "")) for block in output if isinstance(block, dict))
    return "" if output is None else str(output)


def _code_mode_tool(tool: dict[str, Any], finished: Finished) -> ToolCall:
    """A call of the code-mode tool, from the rollout. It has no end if the process died."""
    text = _output_text(tool.get("output"))
    ended = "end" in tool
    return ToolCall(
        str(tool["id"]),
        CODE_MODE_TOOL,
        {"input": tool["input"]},
        text,
        ended and text.startswith(CODE_MODE_FAILED),
        int(tool["start"]),
        int(tool.get("end", finished.ended_us)),
        None,
        not ended and finished.killed is not None,
    )


def child_threads(thread: str, sessions: Path, since_us: int) -> list[str]:
    """Sub-agent sessions of a thread. --json hides their spawn, so the rollouts are asked."""
    found: list[str] = []
    for path in sessions.rglob("rollout-*.jsonl"):
        if path.stat().st_mtime_ns // 1000 < since_us:
            continue
        with path.open(encoding="utf-8", errors="replace") as lines:
            first = lines.readline()
        try:
            meta = json.loads(first).get("payload") or {}
        except ValueError:
            continue
        if isinstance(meta, dict) and meta.get("parent_thread_id") == thread:
            found.append(str(meta["id"]))
    return sorted(found)


def child_work(
    owner: str, thread: str, sessions: Path, model: str
) -> tuple[list[ModelCall], list[ToolCall]]:
    """A sub-agent's calls and tools. Its parent's totals do not include them."""
    rollout = read_rollout(thread, sessions)
    check_session(rollout, model)
    calls = [
        ModelCall(
            str(response["id"]),
            model,
            str(response["text"]),
            _usage(response["usage"]),
            int(response["start"] or 0),
            int(response["end"] or 0),
            None,
            None,
            (),
            owner,
        )
        for response in rollout.responses
    ]
    tools = [
        ToolCall(
            str(tool["id"]),
            str(tool["name"]),
            {"input": tool["input"]},
            _output_text(tool.get("output")),
            False,
            int(tool["start"]),
            int(tool.get("end", tool["start"])),
            owner,
        )
        for tool in rollout.tools.values()
    ]
    return calls, tools


def note_error(errors: list[str], message: str) -> None:
    """A dropped WebSocket says so as an error, and the CLI goes on and finishes the turn."""
    if not message.startswith(TRANSPORT_NOTICES):
        errors.append(message)


def parse(
    finished: Finished,
    rollout: Rollout,
    prompt: str,
    cli_version: str,
    model: str,
    earlier_responses: int = 0,
    sessions: Path = CODEX_SESSIONS,
) -> RunRecord:
    """Tools come from the --json stream and model calls from the rollout's usage records.

    A rollout holds a whole session, so a later turn skips the responses of the ones before.
    """
    arrivals = [line.at_us for line in finished.lines if line.text.strip()]
    events = events_of(tuple(line.text for line in finished.lines))
    thread = ""
    started: dict[str, int] = {}
    in_flight: dict[str, dict[str, Any]] = {}
    tools: list[ToolCall] = []
    children: list[ModelCall] = []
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
            note_error(errors, str(event.get("message", "error")))
        elif kind == "item.started":
            started[str(event["item"]["id"])] = at_us
            in_flight[str(event["item"]["id"])] = event["item"]
        elif kind == "item.completed":
            item = event["item"]
            in_flight.pop(str(item["id"]), None)
            if item["type"] in TOOL_ITEMS:
                tools.append(_tool(item, started.get(str(item["id"]), at_us), at_us))
            elif item["type"] == "agent_message":
                messages.append(str(item.get("text", "")))
            elif item["type"] == "error":
                note_error(errors, str(item.get("message", "error")))
            elif item["type"] not in TEXT_ITEMS:
                unmapped.add(f"item/{item['type']}")
    for item_id, item in in_flight.items():
        if item["type"] in TOOL_ITEMS and finished.killed is not None:
            tools.append(_tool(item, started[item_id], finished.ended_us, True))
    # A rollout holds the whole session: this turn's calls are the ones it started.
    tools += [
        _code_mode_tool(tool, finished)
        for tool in rollout.tools.values()
        if tool["name"] == CODE_MODE_TOOL and int(tool["start"]) >= finished.started_us
    ]
    # The one handle --json gives on a sub-agent is the wait for it.
    waits = [tool for tool in tools if tool.name == "collab_tool_call"]
    for child in child_threads(thread, sessions, finished.started_us) if waits else []:
        nested_calls, nested_tools = child_work(waits[0].call_id, child, sessions, model)
        children += nested_calls
        tools += nested_tools
    if children:
        # The wait stands for the sub-agent, so it starts when the sub-agent's work does.
        start = min(waits[0].start_us, *(call.start_us for call in children))
        tools[tools.index(waits[0])] = replace(waits[0], start_us=start)
    calls = []
    for index, response in enumerate(rollout.responses[earlier_responses:]):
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
        (*calls, *children),
        tuple(tools),
        None,
        tuple(sorted(unmapped)),
        finished.killed,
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
    timeout_s: float | None = None,
    state: Path = STATE,
    sessions: Path = CODEX_SESSIONS,
) -> Completed:
    """A single run: the session's only turn."""
    return session(
        model,
        scenario,
        run_id,
        budget=budget,
        native=native,
        timeout_s=timeout_s,
        state=state,
        sessions=sessions,
    )[0]


def session(
    model: str,
    scenario: Scenario,
    run_id: str,
    *,
    budget: Budget | None = None,
    native: NativeOtlp | None = None,
    timeout_s: float | None = None,
    state: Path = STATE,
    sessions: Path = CODEX_SESSIONS,
) -> list[Completed]:
    """One process per turn in one fresh sandbox. Each is reserved before it starts."""
    guard = budget or Budget(state, sessions)
    cli_version = version()
    box = sandbox.create(scenario.files, state / "sandbox")
    # Work that needs tools is refused before anything is reserved. A judge's answer is not.
    refusal = sandbox_refusal(box) if scenario.steps else None
    if refusal is not None:
        raise RunRejected(f"codex cannot start its sandbox here: {refusal}")
    before = sandbox.manifest(box)
    directory = state / "runs" / run_id
    directory.mkdir(parents=True)  # An existing run directory is evidence: never reuse it.
    schema_path = None
    if scenario.output_schema is not None:
        schema_path = directory / "output-schema.json"
        schema_path.write_text(json.dumps(scenario.output_schema), encoding="utf-8")
    runs: list[Completed] = []
    thread: str | None = None
    responses = 0
    earlier = (0, 0, 0, 0)
    for turn, prompt in enumerate((scenario.prompt, *scenario.turns)):
        suffix = f".{turn}" if turn else ""
        reservation: Reservation = guard.reserve(model, run_id + suffix)
        status = "error"
        excused = False
        try:
            finished = run_streaming(
                arguments(model, scenario, box, native, schema_path, thread),
                cwd=box,
                env=child_environment(native.environment if native else None),
                stdin_text=prompt,
                timeout_s=timeout_s or scenario.timeout_s,
                raw_path=directory / f"stream{suffix}.jsonl",
                kill=kill_plan(scenario),
            )
            (directory / f"stderr{suffix}.txt").write_text(finished.stderr, encoding="utf-8")
            status = "timeout" if finished.timed_out else f"rc={finished.returncode}"
            excused = finished.timed_out or finished.killed is not None
            lines = tuple(line.text for line in finished.lines)
            thread = thread_of(events_of(lines))
            rollout = read_rollout(thread, sessions, finished.killed is not None)
            excused = excused or not rollout.responses
            check_session(rollout, model, finished.killed is not None)
            record = parse(
                finished, rollout, prompt, cli_version, model, responses, sessions=sessions
            )
            responses = len(rollout.responses)
            runs.append(Completed(record, lines, box, before, directory, earlier=earlier))
            # A resumed session's turn.completed counts the whole session so far.
            earlier = truth.codex_usage(lines)
        finally:
            guard.finish(reservation, status, thread, excused)
    return runs
