"""Turn a raw stream into a small committed sample.

Only samples leave target/. Identifiers become stable placeholders, home paths
and emails go, and thinking signatures are dropped, while the structure, the
event order and every token count stay as the CLI wrote them.
"""

import json
import re
from collections import Counter
from collections.abc import Iterable
from pathlib import Path
from typing import Any

UUID = re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
PREFIXED = re.compile(r"\b(msg|toolu|req|resp|call|ctc|exec|item|srvtoolu)_[0-9A-Za-z-]{6,}\b")
HEX_ID = re.compile(r"\b[0-9a-f]{32,64}\b")
EMAIL = re.compile(r"[\w.+-]+@[\w-]+\.[\w.-]+")
RUN_DIR = re.compile(r"[^\s\"'`]*/target/real-llm/sandbox/run-[^/\s\"'`]+")
HOME = re.compile(r"/(?:Users|home)/[^/\s\"'`]+")
# A CLI names a project's directory after its path, with dashes for the slashes.
ENCODED_HOME = re.compile(r"-(?:Users|home)-[^-/\s\"'`]+")
SESSION_ID = re.compile(r'"session_id": "([^"]+)"')
DROPPED_KEYS = {"signature", "messaging_socket_path", "memory_paths"}
ACCOUNT_ATTRIBUTES = ("user.", "organization.")
DROPPED_STREAM = {"content_block_delta", "content_block_start", "content_block_stop"}


def run_ids(runs: Path) -> set[str]:
    """The session id of every stored run: real identifiers, which no commit may hold."""
    ids: set[str] = set()
    for path in runs.glob("*/record*.json"):
        ids.update(SESSION_ID.findall(path.read_text(encoding="utf-8", errors="replace")[:4096]))
    return ids


def holding(paths: Iterable[Path], ids: set[str]) -> list[str]:
    """The files that hold one of these ids, named without the id."""
    found = []
    for path in paths:
        if path.is_file():
            text = path.read_text(encoding="utf-8", errors="replace")
            if ids & (set(UUID.findall(text)) | set(HEX_ID.findall(text))):
                found.append(str(path))
    return found


class Scrubber:
    def __init__(self) -> None:
        self.names: dict[str, str] = {}

    def _name(self, match: re.Match[str]) -> str:
        value = match.group(0)
        prefix = match.group(1) if match.re is PREFIXED else "id"
        return self.names.setdefault(value, f"{prefix}-{len(self.names) + 1:04d}")

    def text(self, value: str) -> str:
        value = RUN_DIR.sub("/sandbox", value)
        value = HOME.sub("/home/user", value)
        value = ENCODED_HOME.sub("-home-user", value)
        value = EMAIL.sub("user@example.invalid", value)
        value = HEX_ID.sub(self._name, value)
        return PREFIXED.sub(self._name, UUID.sub(self._name, value))

    def value(self, value: Any) -> Any:
        if isinstance(value, str):
            return self.text(value)
        if isinstance(value, list):
            return [self.value(item) for item in value]
        if isinstance(value, dict):
            return {key: self.value(item) for key, item in value.items() if key not in DROPPED_KEYS}
        return value


def scrub_stream(source: Path, target: Path) -> int:
    """Copy a stream without the per-token deltas, which only repeat the final text."""
    scrubber = Scrubber()
    lines = []
    for line in source.read_text(encoding="utf-8").splitlines():
        event = json.loads(line)
        if (event.get("event") or {}).get("type") in DROPPED_STREAM:
            continue
        lines.append(json.dumps(scrubber.value(event), sort_keys=True, ensure_ascii=False))
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return len(lines)


def scrub_rollout(source: Path, target: Path) -> int:
    """Keep only the rollout fields the Codex driver reads, nothing about the account."""
    scrubber = Scrubber()
    lines = []
    for line in source.read_text(encoding="utf-8", errors="replace").splitlines():
        value = json.loads(line)
        kind, payload = value.get("type"), value.get("payload")
        if not isinstance(payload, dict):
            continue
        inner = payload.get("type")
        kept: dict[str, Any] | None = None
        if kind == "turn_context":
            kept = {"model": payload.get("model")}
        elif kind == "token_usage_record":
            kept = {"response_id": payload.get("response_id"), "usage": payload.get("usage")}
        elif kind == "event_msg" and inner == "task_started":
            kept = {"type": inner}
        elif kind == "event_msg" and inner == "task_complete":
            kept = {"type": inner, "time_to_first_token_ms": payload.get("time_to_first_token_ms")}
        elif kind == "event_msg" and inner == "token_count":
            limits = payload.get("rate_limits") or {}
            kept = {
                "type": inner,
                "rate_limits": {
                    "primary": {
                        "used_percent": (limits.get("primary") or {}).get("used_percent"),
                    },
                    "credits": {"balance": "1000"},
                },
            }
        elif kind == "response_item" and inner in (
            "custom_tool_call_output",
            "function_call_output",
        ):
            kept = {"type": inner}
        elif kind == "response_item" and inner == "message" and payload.get("role") == "assistant":
            kept = {"type": inner, "role": "assistant", "content": payload.get("content")}
        if kept is not None:
            row = {"timestamp": value.get("timestamp"), "type": kind, "payload": kept}
            lines.append(json.dumps(scrubber.value(row), sort_keys=True, ensure_ascii=False))
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return len(lines)


def scrub_spans(spans: list[dict[str, Any]], target: Path, per_name: int = 1) -> int:
    """Keep a few spans of each name, without the account attributes a CLI attaches."""
    scrubber = Scrubber()
    seen: Counter[str] = Counter()
    kept = []
    for span in spans:
        name = str(span.get("name"))
        seen[name] += 1
        if seen[name] > per_name:
            continue
        attributes = [
            item
            for item in span.get("attributes", [])
            if not str(item.get("key")).startswith(ACCOUNT_ATTRIBUTES)
        ]
        kept.append(scrubber.value({**span, "attributes": attributes}))
    target.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(
        {"spans_seen": dict(seen), "samples": kept}, indent=1, ensure_ascii=False, default=str
    )
    target.write_text(text + "\n", encoding="utf-8")
    return len(kept)
