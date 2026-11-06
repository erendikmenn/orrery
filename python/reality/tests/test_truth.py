"""Ground truth comes from the raw stream and the sandbox, and it reports disagreement."""

import dataclasses
from pathlib import Path

from orrery_reality import claude, sandbox, truth
from orrery_reality.fixtures import SAMPLES, finished

SAMPLE = "claude-haiku-stream.jsonl"


def lines() -> tuple[str, ...]:
    return tuple((SAMPLES / SAMPLE).read_text().splitlines())


def test_claude_totals_read_the_result_event_and_the_tool_blocks() -> None:
    totals = truth.claude_totals(lines())
    assert totals.tool_calls == 3
    assert totals.turns == 4
    assert totals.cost_usd is not None
    assert totals.prompt_tokens == 9320


def test_record_names_files_changed_in_the_sandbox(tmp_path: Path) -> None:
    box = sandbox.create({"a.txt": "1", "b.txt": "2"}, tmp_path)
    before = sandbox.manifest(box)
    (box / "a.txt").write_text("changed")
    (box / "c.txt").write_text("new")
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    row = truth.record(run, truth.claude_totals(lines()), before, box)
    assert row["files_changed"] == {"added": ["c.txt"], "removed": [], "modified": ["a.txt"]}
    assert row["parser_disagreements"] == []
    assert row["tokens"]["total_tokens"] == 9320 + row["tokens"]["output_tokens"]
    assert row["final_text_sha256"] == truth.sha256(run.final_text)


def test_a_parser_disagreement_is_reported(tmp_path: Path) -> None:
    box = sandbox.create({}, tmp_path)
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    totals = dataclasses.replace(truth.claude_totals(lines()), output_tokens=1)
    row = truth.record(run, totals, {}, box)
    assert any("output_tokens" in line for line in row["parser_disagreements"])


def test_a_tool_call_naming_the_repository_is_reported(tmp_path: Path) -> None:
    box = truth.ROOT / "target/real-llm/sandbox/run-x"
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    inside = dataclasses.replace(run.tool_calls[0], arguments={"path": f"{box}/calc.py"})
    outside = dataclasses.replace(run.tool_calls[1], arguments={"path": f"{truth.ROOT}/AGENTS.md"})
    named = truth.outside_sandbox(dataclasses.replace(run, tool_calls=(inside, outside)), box)
    assert named == [outside.call_id]
