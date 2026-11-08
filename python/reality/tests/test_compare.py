"""A difference between the CLI and orrery becomes a failing row, never a rounding."""

from dataclasses import replace
from decimal import Decimal
from typing import Any

import pytest

from orrery_reality import claude, compare
from orrery_reality.adapters import Emitted
from orrery_reality.fixtures import finished
from orrery_reality.transcript import RunRecord
from orrery_reality.truth import sha256


def iso(microseconds: int) -> str:
    seconds, fraction = divmod(microseconds, 1_000_000)
    return f"1970-01-01T00:00:{seconds:02d}.{fraction:06d}Z"


class FakeOrrery:
    """Serves a faithful stored copy of one run, as the LangSmith channel stores it."""

    def __init__(self, run: RunRecord, emitted: Emitted) -> None:
        self.runs: dict[str, dict[str, Any]] = {}
        usage = run.usage
        self.root = {
            "id": emitted.root_id,
            "name": "claude-code",
            "status": "success",
            "start_time": iso(run.started_us),
            "end_time": iso(run.ended_us),
            "thread_id": run.session_id,
            "prompt_tokens": usage.prompt_total,
            "completion_tokens": usage.output,
            "outputs": {"offloaded": False, "value": {"final_text": run.final_text}},
        }
        self.runs[emitted.root_id] = self.root
        for call in run.model_calls:
            self.runs[emitted.calls[call.call_id]] = {
                "id": call.call_id,
                "model": call.model,
                "prompt_tokens": call.usage.prompt_total,
                "completion_tokens": call.usage.output,
                "start_time": iso(call.start_us),
                "end_time": iso(call.end_us),
                "first_token_time": None
                if call.first_token_us is None
                else iso(call.first_token_us),
                "usage_details": {
                    "input_token_details": {
                        "cache_read": call.usage.cache_read,
                        "cache_creation": call.usage.cache_creation,
                    },
                    "output_token_details": {"reasoning": call.usage.reasoning},
                },
                "outputs": {
                    "offloaded": False,
                    "value": {"messages": [{"role": "assistant", "content": call.text}]},
                },
            }
        for tool in run.tool_calls:
            self.runs[emitted.tools[tool.call_id]] = {
                "id": tool.call_id,
                "run_type": "tool",
                "status": "error" if tool.is_error else "success",
                "start_time": iso(tool.start_us),
                "end_time": iso(tool.end_us),
                "inputs": {"offloaded": False, "value": tool.arguments},
                "outputs": {"offloaded": False, "value": {"output": tool.output}},
            }
        self.tree_body = {
            "run_count": len(self.runs),
            "total_tokens": usage.total,
            "total_cost": str(run.cost_usd),
            "runs": [
                {"run_type": "chain"},
                *[{"run_type": "llm"} for _ in run.model_calls],
                *[{"run_type": "tool"} for _ in run.tool_calls],
            ],
        }

    def tree(self, workspace: str, trace_id: str) -> dict[str, Any]:
        return self.tree_body

    def run(self, workspace: str, run_id: str) -> dict[str, Any]:
        return self.runs[run_id]

    def langsmith_run(self, workspace: str, run_id: str) -> dict[str, Any]:
        return {"total_tokens": self.tree_body["total_tokens"], "name": "claude-code"}


def setup() -> tuple[RunRecord, Emitted, dict[str, Any]]:
    run = claude.parse(finished("claude-haiku-stream.jsonl"), "prompt", "v")
    assert run.cost_usd is not None
    run = replace(run, cost_usd=run.cost_usd.quantize(Decimal("1e-9")))
    emitted = Emitted(
        "langsmith",
        "t",
        "root",
        {call.call_id: "c" + call.call_id for call in run.model_calls},
        {tool.call_id: "x" + tool.call_id for tool in run.tool_calls},
    )
    usage = run.usage
    truth = {
        "model_calls": len(run.model_calls),
        "tool_calls": len(run.tool_calls),
        "is_error": False,
        "final_text_sha256": sha256(run.final_text),
        "cost_usd": str(run.cost_usd),
        "tokens": {
            "prompt_tokens": usage.prompt_total,
            "output_tokens": usage.output,
            "total_tokens": usage.total,
            "cache_read_tokens": usage.cache_read,
            "cache_creation_tokens": usage.cache_creation,
            "reasoning_tokens": usage.reasoning,
        },
    }
    return run, emitted, truth


def failing(rows: list[compare.Row]) -> list[str]:
    return [row.fact for row in rows if not row.ok]


def test_a_faithful_copy_matches_every_fact() -> None:
    run, emitted, truth = setup()
    api: Any = FakeOrrery(run, emitted)
    assert failing(compare.compare(api, "w", emitted, run, truth)) == []


@pytest.mark.parametrize(
    ("change", "fact"),
    [
        (lambda api: api.tree_body.update(total_tokens=1), "trace.total_tokens"),
        (lambda api: api.tree_body.update(total_cost="0.1"), "trace.total_cost"),
        (lambda api: api.root.update(status="error"), "root.status"),
        (lambda api: api.root.update(thread_id="other"), "root.thread_id"),
        (
            lambda api: api.root.update(outputs={"value": {"final_text": "changed"}}),
            "root.final_text_sha256",
        ),
    ],
)
def test_each_changed_fact_fails_its_row(change: Any, fact: str) -> None:
    run, emitted, truth = setup()
    api: Any = FakeOrrery(run, emitted)
    change(api)
    assert fact in failing(compare.compare(api, "w", emitted, run, truth))


def test_a_changed_tool_output_fails_its_row() -> None:
    run, emitted, truth = setup()
    api: Any = FakeOrrery(run, emitted)
    tool = run.tool_calls[0]
    api.runs[emitted.tools[tool.call_id]]["outputs"]["value"] = {"output": "changed"}
    assert f"tool.{tool.call_id}.output" in failing(compare.compare(api, "w", emitted, run, truth))


def test_one_microsecond_of_timing_drift_fails() -> None:
    run, emitted, truth = setup()
    api: Any = FakeOrrery(run, emitted)
    api.root["end_time"] = iso(run.ended_us + 1)
    assert "root.end_us" in failing(compare.compare(api, "w", emitted, run, truth))


def test_no_cli_cost_means_no_cost_claim() -> None:
    run, emitted, truth = setup()
    api: Any = FakeOrrery(run, emitted)
    api.tree_body["total_cost"] = "9"
    truth["cost_usd"] = None
    rows = compare.compare(api, "w", emitted, run, truth)
    assert [row.ok for row in rows if row.fact.startswith("trace.total_cost")] == [True]


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        ("plain text", {"output": "plain text"}),
        ("5\n", {"output": 5}),
        ('{"changes": []}', {"changes": []}),
        ("[1, 2]", {"output": [1, 2]}),
    ],
)
def test_otlp_payload_expectation_follows_the_contract(text: str, expected: Any) -> None:
    assert compare.otlp_payload(text, "output") == expected


def test_a_row_that_cannot_disagree_is_no_fact() -> None:
    rows = [
        compare.Row("root.end_us", 1, 1, True),
        compare.Row("trace.total_cost" + compare.NOT_A_FACT, None, "0.1", True),
    ]
    assert compare.facts_in(compare.rows_json(rows)) == 1
