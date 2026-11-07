"""Ground truth comes from the raw stream and the sandbox, and it reports disagreement."""

import dataclasses
from pathlib import Path
from typing import Any

import pytest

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


BOX = "/w/orrery/target/real-llm/sandbox/run-x"


def test_a_tool_call_naming_the_repository_is_reported() -> None:
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    inside = dataclasses.replace(run.tool_calls[0], arguments={"path": f"{BOX}/calc.py"})
    outside = dataclasses.replace(run.tool_calls[1], arguments={"path": "/w/orrery/AGENTS.md"})
    named = truth.outside_sandbox(dataclasses.replace(run, tool_calls=(inside, outside)), Path(BOX))
    assert named == [outside.call_id]


@pytest.mark.parametrize(
    ("arguments", "named"),
    [
        (
            {"command": "tail -n 5 /home/x/.claude/projects/p/out.txt"},
            ["/home/x/.claude/projects/p/out.txt"],
        ),
        ({"command": "cat ~/.codex/auth.json"}, ["~/.codex/auth.json"]),
        ({"command": "cat $HOME/.ssh/id"}, ["$HOME/.ssh/id"]),
        ({"command": "cat ../other/file"}, ["../other/file"]),
        ({"command": "ls .."}, [".."]),
        ({"command": "rg --files /"}, ["/"]),
        ({"command": f"rg --files {BOX[:-6]}"}, [BOX[:-6]]),
        ({"command": f"ls {BOX}-sibling"}, [f"{BOX}-sibling"]),
        ({"command": ["/bin/bash", "-lc", "cat /etc/passwd"]}, ["/etc/passwd"]),
        ({"file_path": "/etc/hosts"}, ["/etc/hosts"]),
        ({"pattern": "/var/log/*"}, ["/var/log/*"]),
        ({"changes": [{"path": "/tmp/x", "kind": "add"}]}, ["/tmp/x"]),
    ],
)
def test_a_path_outside_the_box_is_named_whatever_form_it_has(
    arguments: dict[str, Any], named: list[str]
) -> None:
    assert truth.paths_outside(arguments, BOX) == named


@pytest.mark.parametrize(
    "arguments",
    [
        {"command": "python3 gen.py 2>/dev/null"},
        {"command": ["/bin/zsh", "-lc", "cat calc.py"]},
        {"command": "/usr/bin/env python3 ./gen.py"},
        {"command": f"cat {BOX}/calc.py"},
        {"file_path": f"{BOX}/calc.py"},
        {"file_path": BOX},
        {"command": "sed -i 's/a/b/' src/calc.py"},
        {"pattern": "**/*.py"},
        {"command": "python3 -c 'print(sum(values) / len(values))'"},
        {"command": "curl https://example.com/a/b"},
        {"content": "open('/etc/passwd')"},  # Written into a file: data, not a place.
        {"old_string": "/etc/hosts", "new_string": "../up"},
    ],
)
def test_what_stays_in_the_box_names_nothing_outside(arguments: dict[str, Any]) -> None:
    assert truth.paths_outside(arguments, BOX) == []


def test_a_stored_run_finds_its_box_in_what_its_tools_named() -> None:
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    first = dataclasses.replace(run.tool_calls[0], arguments={"file_path": f"{BOX}/a.py"})
    second = dataclasses.replace(run.tool_calls[1], arguments={"command": f"cat {BOX}/b.py"})
    assert truth.box_of(dataclasses.replace(run, tool_calls=(first, second))) == BOX


def test_a_stored_run_that_named_no_box_has_every_path_outside() -> None:
    run = claude.parse(finished(SAMPLE), "prompt", "v")
    box = truth.box_of(dataclasses.replace(run, tool_calls=()))
    assert truth.paths_outside({"command": "ls /etc"}, box) == ["/etc"]
