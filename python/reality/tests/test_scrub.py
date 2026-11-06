"""Committed samples carry structure and counts, not identifiers."""

import json
from pathlib import Path

import pytest

from orrery_reality.scrub import Scrubber, scrub_rollout, scrub_spans, scrub_stream


def test_identifiers_are_stable_placeholders() -> None:
    scrubber = Scrubber()
    first = scrubber.text("session 3c33194c-0379-47a4-83a5-70020bf85d8e")
    second = scrubber.text("again 3c33194c-0379-47a4-83a5-70020bf85d8e and msg_011CgmKjcvWe")
    assert first == "session id-0001"
    assert second == "again id-0001 and msg-0002"


def test_home_paths_emails_and_signatures_go() -> None:
    value = {
        "signature": "secret-ish",
        "cwd": "/Users/someone/x/target/real-llm/sandbox/run-abc/file.py",
        "other": "/Users/someone/y",
        "mail": "a.b@example.com",
    }
    assert Scrubber().value(value) == {
        "cwd": "/sandbox/file.py",
        "other": "/home/user/y",
        "mail": "user@example.invalid",
    }


@pytest.mark.parametrize(
    ("value", "clean"),
    [
        ("/home/dev/Projects/x", "/home/user/Projects/x"),
        ("/Users/someone/Projects/x", "/home/user/Projects/x"),
        ("cd '/home/some.one/x'", "cd '/home/user/x'"),
        ("/home/dev/w/target/real-llm/sandbox/run-abc/calc.py", "/sandbox/calc.py"),
        ("/home/user/x", "/home/user/x"),
        (
            "/private/tmp/claude-501/-Users-someone-Projects-x/out",
            "/private/tmp/claude-501/-home-user-Projects-x/out",
        ),
        ("/tmp/claude-1100/-home-dev-Projects-x/out", "/tmp/claude-1100/-home-user-Projects-x/out"),
    ],
)
def test_a_home_path_of_either_system_goes(value: str, clean: str) -> None:
    assert Scrubber().text(value) == clean


def test_stream_scrub_drops_token_deltas_and_keeps_usage(tmp_path: Path) -> None:
    source = tmp_path / "in.jsonl"
    source.write_text(
        '{"type":"stream_event","event":{"type":"content_block_delta"}}\n'
        '{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":5}}}\n'
    )
    assert scrub_stream(source, tmp_path / "out.jsonl") == 1
    assert json.loads((tmp_path / "out.jsonl").read_text())["event"]["usage"]["output_tokens"] == 5


def test_rollout_scrub_keeps_only_named_fields(tmp_path: Path) -> None:
    source = tmp_path / "in.jsonl"
    row = {"type": "session_meta", "payload": {"creator_user_id": "user-1"}}
    used = {
        "timestamp": "t",
        "type": "token_usage_record",
        "payload": {"response_id": "resp_abcdefgh", "usage": {"a": 1}, "session_id": "s"},
    }
    source.write_text(json.dumps(row) + "\n" + json.dumps(used) + "\n")
    assert scrub_rollout(source, tmp_path / "out.jsonl") == 1
    text = (tmp_path / "out.jsonl").read_text()
    assert "creator" not in text
    assert "session_id" not in text


def test_span_samples_keep_one_per_name_and_drop_account_attributes(tmp_path: Path) -> None:
    attribute = {"key": "user.email", "value": {"stringValue": "a@example.com"}}
    model = {"key": "model", "value": {"stringValue": "m"}}
    spans = [
        {"name": "a", "attributes": [attribute, model]},
        {"name": "a", "attributes": []},
        {"name": "b", "traceId": "0123456789abcdef0123456789abcdef"},
    ]
    assert scrub_spans(spans, tmp_path / "out.json") == 2
    value = json.loads((tmp_path / "out.json").read_text())
    assert value["spans_seen"] == {"a": 2, "b": 1}
    assert value["samples"][0]["attributes"] == [model]
    assert value["samples"][1]["traceId"] == "id-0001"
