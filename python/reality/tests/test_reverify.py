"""What a replay may change, what it reads and what it leaves alone, without a stack."""

import json
from pathlib import Path

import pytest

from orrery_reality import campaign, corpus, recorder, reverify, tally
from orrery_reality.budget import HAIKU

Send = tuple[str, str, bytes, dict[str, str], int]
PATH = "/langsmith/runs"
HEADERS = {"content-type": "application/json", "x-tenant-id": "old"}


def ledger(path: Path, sends: list[Send]) -> Path:
    written = recorder.Ledger(path, "scenario", "workspace")
    for method, target, body, headers, status in sends:
        req, attempt = written.request(method, target, body, headers)
        written.answer(req, attempt, status, b"", {})
    return path


def run(body: bytes, workspace: str = "old", status: int = 200) -> Send:
    return ("POST", PATH, body, {**HEADERS, "x-tenant-id": workspace}, status)


def test_only_the_workspace_header_may_change(tmp_path: Path) -> None:
    source = ledger(tmp_path / "a.jsonl", [run(b"one"), run(b"two")])
    again = ledger(
        tmp_path / "b.jsonl",
        [run(b"one", "new"), run(b"two", "new")],
    )
    assert corpus.wire_changes(source, again, "new") == []


def test_a_changed_body_is_a_failure(tmp_path: Path) -> None:
    source = ledger(tmp_path / "a.jsonl", [run(b"one")])
    again = ledger(tmp_path / "b.jsonl", [run(b"uno", "new")])
    assert corpus.wire_changes(source, again, "new") == ["send 0: body"]


def test_another_order_is_a_failure(tmp_path: Path) -> None:
    source = ledger(tmp_path / "a.jsonl", [run(b"one"), run(b"two")])
    again = ledger(
        tmp_path / "b.jsonl",
        [run(b"two", "new"), run(b"one", "new")],
    )
    assert corpus.wire_changes(source, again, "new") == ["send 0: body", "send 1: body"]


def test_an_answer_that_changed_is_a_failure(tmp_path: Path) -> None:
    source = ledger(tmp_path / "a.jsonl", [run(b"one")])
    again = ledger(tmp_path / "b.jsonl", [run(b"one", "new", 500)])
    assert corpus.wire_changes(source, again, "new") == ["send 0: status"]


def test_a_lost_send_is_a_failure(tmp_path: Path) -> None:
    source = ledger(tmp_path / "a.jsonl", [run(b"one"), run(b"two")])
    again = ledger(tmp_path / "b.jsonl", [run(b"one", "new")])
    assert corpus.wire_changes(source, again, "new") == ["2 sends recorded, 1 resent"]


def test_a_read_of_the_server_info_is_all_that_stays_behind(tmp_path: Path) -> None:
    info = ("GET", "/langsmith/info", b"", {"x-tenant-id": "old"}, 200)
    other = ("POST", "/langsmith/sessions", b"{}", {"x-tenant-id": "old"}, 200)
    source = ledger(tmp_path / "a.jsonl", [info])
    assert corpus.wire_changes(source, tmp_path / "missing.jsonl", "new") == []
    source = ledger(tmp_path / "b.jsonl", [other])
    assert corpus.wire_changes(source, tmp_path / "missing.jsonl", "new") == [
        "not resendable: POST /langsmith/sessions"
    ]


def test_sources_keep_the_order_they_were_captured_in(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(tally, "STATE", tmp_path)
    for name, started in (("b", 2), ("a", 1)):
        directory = tmp_path / "runs" / f"compare-field-{name}"
        directory.mkdir(parents=True)
        state = {"job": {"tag": "field", "scenario": name}, "started_us": started}
        (directory / "capture.json").write_text(json.dumps(state))
    assert [state["job"]["scenario"] for _, state in reverify.sources("field")] == ["a", "b"]


def test_a_replay_refuses_to_write_over_its_source() -> None:
    with pytest.raises(ValueError, match="never writes over"):
        reverify.run("field", "field", None, None)  # type: ignore[arg-type]


def test_a_job_that_was_refused_stays_refused_and_sends_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(campaign, "STATE", tmp_path)
    monkeypatch.setattr(reverify.pipeline, "revision", lambda: "head")
    source = tmp_path / "source"
    state = {
        "job": {"tag": "field", "scenario": "bad", "model": HAIKU, "repeat": 1},
        "workspace": "old",
        "projects": {},
        "revision": "then",
        "started_us": 1,
        "stopped": "RunRejected: no init",
    }
    fresh = reverify.resend(source, state, "new", None)  # type: ignore[arg-type]
    assert fresh["stopped"] == "RunRejected: no init"
    assert fresh["workspace"] is None
    assert fresh["replay_of"]["workspace"] == "old"
    assert reverify.alive(None, fresh)  # type: ignore[arg-type]
