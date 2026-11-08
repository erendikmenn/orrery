"""Ground truth against what orrery returns, one row per fact, per channel.

Expected values come from the CLI and the sandbox. Observed values come only
from orrery's public read API. A row that differs is a finding, not a tolerance
to tune: nothing here rounds beyond the 9 decimal places orrery's cost type holds.
"""

import json
from collections import Counter
from dataclasses import asdict, dataclass
from datetime import UTC, datetime, timedelta
from decimal import ROUND_HALF_UP, Decimal
from typing import Any

from .adapters import Emitted
from .orrery_api import Orrery
from .transcript import RunRecord
from .truth import sha256

EPOCH = datetime(1970, 1, 1, tzinfo=UTC)


# Kept for the reader, with nothing to hold it against: it cannot fail, so it counts as no fact.
NOT_A_FACT = " (no CLI value)"


@dataclass(frozen=True)
class Row:
    fact: str
    expected: Any
    observed: Any
    ok: bool


def _value(api: Orrery, workspace: str, run: dict[str, Any], field: str) -> Any:
    """A stored payload, fetched in full when it was offloaded."""
    value = run.get(field)
    if not isinstance(value, dict):
        return value
    if value.get("offloaded"):
        return api.payload(workspace, str(run["id"]), field)
    return value.get("value")


def _micros(value: str | None) -> int | None:
    if value is None:
        return None
    moment = datetime.fromisoformat(value.replace("Z", "+00:00"))
    return (moment - EPOCH) // timedelta(microseconds=1)


def _cost(value: Any) -> Decimal | None:
    return None if value is None else Decimal(str(value))


def _text_of(outputs: Any) -> str | None:
    """The assistant text in either channel's output shape."""
    if not isinstance(outputs, dict):
        return None
    if "final_text" in outputs:
        return str(outputs["final_text"])
    messages = outputs.get("messages")
    if isinstance(messages, list) and messages and isinstance(messages[-1], dict):
        return str(messages[-1].get("content"))
    return None


def otlp_payload(text: str, key: str) -> Any:
    """What data-model 4.1 makes of a text attribute: JSON text is parsed, the rest is wrapped.

    A tool that printed "5\n" therefore reads back as the number 5. The contract
    asks for that, so the comparison expects it; the original text stays in the
    span attributes.
    """
    try:
        value = json.loads(text)
    except ValueError:
        return {key: text}
    return value if isinstance(value, dict) else {key: value}


def stopped_rows(
    api: Orrery, workspace: str, emitted: Emitted, run: RunRecord, truth: dict[str, Any]
) -> list[Row]:
    """A killed run: what was sent must be there, and what never ended must still be open.

    On the LangSmith channel the root was posted, and it has no end. On the OTel channel a
    span leaves the process when it ends, so the root and every open call were never sent:
    the finished children are orphans in a trace that has no root.
    """
    rows: list[Row] = []

    def check(fact: str, expected: Any, observed: Any) -> None:
        rows.append(Row(fact, expected, observed, expected == observed))

    def present(run_id: str) -> dict[str, Any] | None:
        response = api.client.get(f"/api/v1/runs/{run_id}", headers={"x-workspace-id": workspace})
        return dict(response.json()) if response.status_code == 200 else None

    sends_open = emitted.channel == "langsmith"
    groups = [
        ("root", emitted.root_id, True, run.started_us),
        *(
            (f"call.{call.call_id}", emitted.calls[call.call_id], call.open, call.start_us)
            for call in run.model_calls
        ),
        *(
            (f"tool.{tool.call_id}", emitted.tools[tool.call_id], tool.open, tool.start_us)
            for tool in run.tool_calls
        ),
    ]
    for label, run_id, is_open, start in groups:
        stored = present(run_id)
        if is_open and not sends_open:
            check(label + ".never_sent", None, stored and stored.get("id"))
            continue
        check(label + ".stored", True, stored is not None)
        if stored is None:
            continue
        check(label + ".start_us", start, _micros(stored.get("start_time")))
        check(label + ".has_end", not is_open, stored.get("end_time") is not None)
        if is_open:
            check(label + ".status", "pending", stored.get("status"))
    return rows


def compare(
    api: Orrery,
    workspace: str,
    emitted: Emitted,
    run: RunRecord,
    truth: dict[str, Any],
    parents: int = 0,
) -> list[Row]:
    """`parents` counts runs above this one in its trace, owned by another process."""
    if run.stopped is not None:
        return stopped_rows(api, workspace, emitted, run, truth)
    rows: list[Row] = []

    def check(fact: str, expected: Any, observed: Any) -> None:
        rows.append(Row(fact, expected, observed, expected == observed))

    tree = api.tree(workspace, emitted.trace_id)
    nodes = tree["runs"]
    kinds = Counter(node["run_type"] for node in nodes)
    tokens = truth["tokens"]
    check(
        "trace.run_count",
        1 + parents + len(run.model_calls) + len(run.tool_calls),
        tree["run_count"],
    )
    check("trace.llm_runs", len(run.model_calls), kinds["llm"])
    check("trace.tool_runs", len(run.tool_calls), kinds["tool"])
    # A run that never reached a model states no tokens at all, not zero of them.
    spoke = bool(run.model_calls)
    check("trace.total_tokens", tokens["total_tokens"] if spoke else None, tree.get("total_tokens"))

    root = api.run(workspace, emitted.root_id)
    check(
        "root.prompt_tokens", tokens["prompt_tokens"] if spoke else None, root.get("prompt_tokens")
    )
    check(
        "root.completion_tokens",
        tokens["output_tokens"] if spoke else None,
        root.get("completion_tokens"),
    )
    check("root.status", "error" if truth["is_error"] else "success", root.get("status"))
    check("root.start_us", run.started_us, _micros(root.get("start_time")))
    check("root.end_us", run.ended_us, _micros(root.get("end_time")))
    check("root.thread_id", run.session_id, root.get("thread_id"))
    outputs = _value(api, workspace, root, "outputs")
    check("root.final_text_sha256", truth["final_text_sha256"], sha256(_text_of(outputs) or ""))
    if truth["cost_usd"] is not None:
        expected = Decimal(truth["cost_usd"]).quantize(Decimal("1e-9"), ROUND_HALF_UP)
        check("trace.total_cost", expected, _cost(tree.get("total_cost")))
    else:
        rows.append(Row("trace.total_cost" + NOT_A_FACT, None, tree.get("total_cost"), True))

    cache_read = cache_creation = reasoning = 0
    for call in run.model_calls:
        stored = api.run(workspace, emitted.calls[call.call_id])
        label = "call." + call.call_id
        details = stored.get("usage_details") or {}
        if isinstance(details, dict) and "value" in details:
            details = details["value"]
        inputs = details.get("input_token_details") or {}
        outputs_detail = details.get("output_token_details") or {}
        cache_read += int(inputs.get("cache_read") or 0)
        cache_creation += int(inputs.get("cache_creation") or 0)
        reasoning += int(outputs_detail.get("reasoning") or 0)
        check(label + ".model", call.model, stored.get("model"))
        check(label + ".prompt_tokens", call.usage.prompt_total, stored.get("prompt_tokens"))
        check(label + ".completion_tokens", call.usage.output, stored.get("completion_tokens"))
        check(label + ".start_us", call.start_us, _micros(stored.get("start_time")))
        check(label + ".end_us", call.end_us, _micros(stored.get("end_time")))
        check(
            label + ".first_token_us", call.first_token_us, _micros(stored.get("first_token_time"))
        )
        check(label + ".text", call.text, _text_of(_value(api, workspace, stored, "outputs")))
    check("usage.cache_read_tokens", tokens["cache_read_tokens"], cache_read)
    check("usage.cache_creation_tokens", tokens["cache_creation_tokens"], cache_creation)
    check("usage.reasoning_tokens", tokens["reasoning_tokens"] or 0, reasoning)

    for tool in run.tool_calls:
        stored = api.run(workspace, emitted.tools[tool.call_id])
        label = "tool." + tool.call_id
        check(label + ".type", "tool", stored.get("run_type"))
        check(label + ".input", tool.arguments, _value(api, workspace, stored, "inputs"))
        expected_output: Any = {"output": tool.output}
        if emitted.channel == "otel":
            expected_output = otlp_payload(tool.output, "output") if tool.output else None
        check(label + ".output", expected_output, _value(api, workspace, stored, "outputs"))
        check(label + ".status", "error" if tool.is_error else "success", stored.get("status"))
        check(label + ".start_us", tool.start_us, _micros(stored.get("start_time")))
        check(label + ".end_us", tool.end_us, _micros(stored.get("end_time")))

    compat = api.langsmith_run(workspace, emitted.root_id)
    check(
        "langsmith.total_tokens",
        tokens["total_tokens"] if spoke else None,
        compat.get("total_tokens"),
    )
    check("langsmith.name", root.get("name"), compat.get("name"))
    return rows


def facts_in(rows: list[dict[str, Any]]) -> int:
    """How many rows could have disagreed."""
    return sum(not str(row["fact"]).endswith(NOT_A_FACT) for row in rows)


def rows_json(rows: list[Row]) -> list[dict[str, Any]]:
    return json.loads(json.dumps([asdict(row) for row in rows], default=str))  # type: ignore[no-any-return]
