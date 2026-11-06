"""Scrubbing keeps a body's framing, and a fixture holds nothing personal."""

import json
from pathlib import Path

import pytest
import zstandard
from orrery_oracle_live.drivers import Operation, langsmith

from orrery_reality import corpus

MAX_CORPUS_BYTES = 1_000_000
EMAIL = "someone@mail.example"
HOME = "/Users/someone/Projects/thing"
SESSION = "5767cf54-2c7c-4f47-b549-bb3133a68c05"
RUN = "01a1b01c-869b-7134-8d34-ed178c48d701"


def body_with_secrets() -> bytes:
    return json.dumps(
        {
            "user.email": EMAIL,
            "file_path": HOME + "/calc.py",
            "session": SESSION,
            "id": "msg_01ABCDEFGH",
        }
    ).encode()


def test_a_scrub_keeps_every_length_and_removes_the_values() -> None:
    body = body_with_secrets()
    scrubber = corpus.Scrubber([SESSION])
    scrubber.learn(json.loads(body))
    clean = scrubber.bytes(body)
    assert len(clean) == len(body)
    for value in (EMAIL, "/Users/", SESSION, "msg_01ABCDEFGH"):
        assert value.encode() not in clean
    assert json.loads(clean)["id"].startswith("msg_")


def test_a_scrub_leaves_binary_framing_alone() -> None:
    value = "msg_01ABCDEFGH"
    scrubber = corpus.Scrubber()
    scrubber.learn({"id": value})
    # A length byte that reads as a letter follows the value, as protobuf can have it.
    body = value.encode() + b"Jrest"
    assert scrubber.bytes(body).endswith(b"Jrest")


def test_a_scrub_is_stable_within_a_run() -> None:
    scrubber = corpus.Scrubber([SESSION])
    assert scrubber.bytes(SESSION.encode()) == scrubber.bytes(SESSION.encode())
    assert scrubber.bytes(SESSION.encode()) != SESSION.encode()


@pytest.mark.parametrize("encoding", ["zstd", "gzip", None])
def test_a_body_compresses_back_the_way_it_came(encoding: str | None) -> None:
    packed = corpus.compress(b"hello" * 100, encoding)
    assert corpus.decompress(packed, encoding) == b"hello" * 100


def test_zstd_is_a_stream_with_no_declared_size_as_the_sdk_sends_it() -> None:
    frame = corpus.compress(b"hello", "zstd")
    assert zstandard.frame_content_size(frame) == -1


def test_scrub_wire_replaces_the_workspace_and_the_project() -> None:
    project = "01a1b01c-869b-7134-8d34-ed178c48d799"
    row = corpus.Wire(
        "POST",
        "/v1/traces",
        "otlp-http-json",
        {"x-workspace-id": "real-workspace", "content-type": "application/json"},
        json.dumps({"session": project}).encode(),
    )
    clean = corpus.scrub_wire(row, corpus.Scrubber(), project)
    assert clean.headers["x-workspace-id"] == corpus.WORKSPACE_PLACEHOLDER
    assert project.encode() not in clean.body
    assert corpus.bind(clean, project).body == row.body


def test_wires_survive_a_file(tmp_path: Path) -> None:
    request = langsmith([Operation("post", {"id": RUN})], "zstd")
    row = corpus.Wire(request.method, request.path, request.protocol, request.headers, request.body)
    path = tmp_path / "wire.jsonl"
    corpus.write_wires(path, [row])
    assert corpus.read_wires(path) == [row]


def test_a_digest_names_no_project() -> None:
    project = "01a1b01c-869b-7134-8d34-ed178c48d799"
    state = {
        "runs": {
            RUN: {
                "native": {"name": "n", "project_id": project},
                "langsmith": {"session_id": project},
                "payloads": {},
            }
        },
        "trees": {},
        "stats": {"project": project},
        "threads": {},
        "queries": {"all": 1},
    }
    other = json.loads(json.dumps(state).replace(project, "01a1b01c-869b-7134-8d34-ed178c48d798"))
    assert corpus.digest_state(state, project) == corpus.digest_state(
        other, "01a1b01c-869b-7134-8d34-ed178c48d798"
    )
