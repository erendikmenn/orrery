"""Scrubbing keeps a body's framing, and a fixture holds nothing personal."""

import json
import os
from collections.abc import Iterator
from concurrent.futures import Future
from pathlib import Path
from typing import Any

import pytest
import zstandard
from orrery_oracle_live.drivers import Operation, langsmith

from orrery_reality import campaign, corpus, matrix, recorder, snapshot
from orrery_reality.orrery_api import Orrery
from orrery_reality.scenario import SCENARIOS

MAX_CORPUS_BYTES = 1_000_000
EMAIL = "someone@mail.example"
HOME = "/Users/someone/Projects/thing"
SESSION = "0b6f1d2e-7c44-4a9e-9d3a-52e8c1f0a6b7"
RUN = "01a1b01c-869b-7134-8d34-ed178c48d701"


def body_with_secrets(home: str = HOME) -> bytes:
    return json.dumps(
        {
            "user.email": EMAIL,
            "file_path": home + "/calc.py",
            "session": SESSION,
            "id": "msg_01ABCDEFGH",
        }
    ).encode()


@pytest.mark.parametrize(
    "home",
    [
        HOME,
        "/home/someone/Projects/thing",
        "/home/someone",
        "/private/tmp/claude-501/-Users-someone-Projects-thing",
        "/tmp/claude-1100/-home-someone-Projects-thing",
    ],
)
def test_a_scrub_keeps_every_length_and_removes_the_values(home: str) -> None:
    body = body_with_secrets(home)
    scrubber = corpus.Scrubber([SESSION])
    scrubber.learn(json.loads(body))
    clean = scrubber.bytes(body)
    assert len(clean) == len(body)
    for value in (EMAIL, home, SESSION, "msg_01ABCDEFGH"):
        assert value.encode() not in clean
    for pattern in corpus.FORBIDDEN:
        assert not pattern.search(clean)
    assert json.loads(clean)["id"].startswith("msg_")


@pytest.mark.parametrize(
    "text",
    [
        b"/Users/someone/x",
        b"/home/someone/x",
        b"-Users-someone-x",
        b"-home-someone-x",
        b"a@mail.example",
    ],
)
def test_what_a_fixture_must_not_hold_is_found(text: bytes) -> None:
    assert any(pattern.search(text) for pattern in corpus.FORBIDDEN)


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


FIXTURES = corpus.fixtures()
IDS = [f"{directory.name}-{channel}" for directory, channel, _ in FIXTURES]


def test_the_corpus_is_small_and_covers_what_it_says() -> None:
    assert sum(path.stat().st_size for path in corpus.CORPUS.rglob("*")) < MAX_CORPUS_BYTES
    channels = {channel for _, channel, _ in FIXTURES}
    assert channels == {"langsmith", "otel", "native"}
    encodings = {
        row.headers.get("content-encoding")
        for directory, channel, _ in FIXTURES
        for row in corpus.read_wires(directory / f"{channel}.wire.jsonl")
    }
    assert encodings == {None, "zstd"}


@pytest.mark.parametrize(
    ("name", "scenario", "source", "channels"), corpus.SUBSET, ids=[row[0] for row in corpus.SUBSET]
)
def test_a_subset_row_names_a_run_a_campaign_makes(
    name: str, scenario: str, source: str, channels: tuple[str, ...]
) -> None:
    assert scenario in SCENARIOS
    assert matrix.SEARCH_TERM[scenario]
    assert set(channels) <= set(corpus.ALL_CHANNELS)
    if "{tag}" in source:
        runs = {job.run_id for job in campaign.jobs_of("t", (scenario,), campaign.MODELS, 1)}
        assert source.format(tag="t") in runs


def test_a_refresh_rewrites_what_reads_back_and_leaves_the_wires_alone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "manifest.json").write_text(json.dumps({"cases": ["one"]}))
    fixture = tmp_path / "one"
    fixture.mkdir()
    (fixture / "fixture.json").write_text(json.dumps({"channels": ["otel"]}))
    (fixture / "otel.wire.jsonl").write_text("the bytes\n")
    (fixture / "otel.expected.json").write_text("{}\n")
    monkeypatch.setattr(corpus, "CORPUS", tmp_path)
    monkeypatch.setattr(corpus, "replay_fixture", lambda *_: {"runs": {"é": 1}})
    assert corpus.refresh(None)["fixtures"] == 1  # type: ignore[arg-type]
    assert json.loads((fixture / "otel.expected.json").read_text()) == {"runs": {"é": 1}}
    assert (fixture / "otel.wire.jsonl").read_text() == "the bytes\n"


@pytest.mark.parametrize(("directory", "channel", "meta"), FIXTURES, ids=IDS)
def test_a_fixture_decodes_and_holds_nothing_personal(
    directory: Path, channel: str, meta: dict[str, Any]
) -> None:
    rows = corpus.read_wires(directory / f"{channel}.wire.jsonl")
    assert len(rows) == meta["requests"][channel]
    for row in rows:
        encoding = row.headers.get("content-encoding")
        plain = corpus.decompress(row.body, encoding)
        for pattern in corpus.FORBIDDEN:
            assert not pattern.search(plain)
        assert row.headers.get("x-workspace-id", "<workspace>") == corpus.WORKSPACE_PLACEHOLDER
        assert row.headers.get("x-tenant-id", "<workspace>") == corpus.WORKSPACE_PLACEHOLDER
        assert recorder.operations_of(row.method, row.path, row.protocol, row.body, row.headers)
        assert not set(row.headers) & recorder.CREDENTIALS


@pytest.mark.parametrize(("directory", "channel", "meta"), FIXTURES, ids=IDS)
def test_an_expected_file_names_every_run_of_its_fixture(
    directory: Path, channel: str, meta: dict[str, Any]
) -> None:
    expected = json.loads((directory / f"{channel}.expected.json").read_text(encoding="utf-8"))
    assert len(expected["runs"]) == expected["queries"]["all"] > 0
    assert meta["traces"][channel]


@pytest.fixture
def api() -> Iterator[Orrery]:
    endpoint = os.environ.get("ORRERY_E2E_ENDPOINT")
    if not endpoint:
        pytest.skip("ORRERY_E2E_ENDPOINT is not set; run the suite with `just e2e`")
    client = Orrery(endpoint)
    yield client
    client.close()


@pytest.mark.e2e
@pytest.mark.parametrize(("directory", "channel", "meta"), FIXTURES, ids=IDS)
def test_real_traffic_reads_back_as_it_was_recorded(
    api: Orrery, directory: Path, channel: str, meta: dict[str, Any]
) -> None:
    expected = json.loads((directory / f"{channel}.expected.json").read_text(encoding="utf-8"))
    assert corpus.replay_fixture(api, directory, channel, meta) == expected


def test_a_sample_is_even_and_a_small_project_stays_whole() -> None:
    ids = [str(index) for index in range(10)]
    assert snapshot.even_sample(ids, None) == ids
    assert snapshot.even_sample(ids, 20) == ids
    assert snapshot.even_sample(ids, 5) == ["0", "2", "4", "6", "8"]


def test_a_stored_snapshot_narrows_to_what_a_sample_read() -> None:
    full = {"runs": {"a": 1, "b": 2}, "stats": 3, "old": 4}
    sampled = {"runs": {"b": 2}, "stats": 3}
    assert snapshot.narrowed(full, sampled) == sampled


def comparison(home: Path, kinds: dict[str, str]) -> None:
    """Case files of a comparison under `home`, one per label, of the given kind."""
    (home / "cases").mkdir(parents=True)
    for label, kind in kinds.items():
        (home / "cases" / f"{label}.json").write_text(json.dumps({"case": {"kind": kind}}))


def test_the_real_cases_of_a_finished_campaign_are_the_ones_its_index_names(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(matrix, "COMPARE", tmp_path)
    comparison(tmp_path / "done", {"a": "real", "b": "real", "twin": "mock"})
    (tmp_path / "done" / "index.json").write_text(json.dumps({"cases": ["a", "twin"]}))
    assert corpus.real_labels("done") == ["a"]


def test_a_replay_that_was_never_finished_proves_every_real_case_it_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`campaign-finish` writes the index and runs the judges; a no-cost replay skips both."""
    monkeypatch.setattr(matrix, "COMPARE", tmp_path)
    comparison(tmp_path / "replay", {"b": "real", "a": "real", "twin": "mock"})
    assert corpus.real_labels("replay") == ["a", "b"]


def proved_campaign(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> list[str]:
    """Two cases of a comparison, whose stack calls only say that they happened."""
    monkeypatch.setattr(corpus, "PROOFS", tmp_path)
    monkeypatch.setattr(corpus, "real_labels", lambda _: ["a", "b"])
    monkeypatch.setattr(corpus, "_case", lambda *_: {"case": {"directory": "run"}})
    sent: list[str] = []

    def resend(_: Any, __: str, label: str, ___: str) -> dict[str, Any]:
        sent.append(label)
        return {"label": label}

    monkeypatch.setattr(corpus, "resend", resend)
    return sent


class Api:
    def workspace(self, _: str) -> str:
        return "workspace"


class Pool:
    """The executor without processes: the row is computed where it is submitted."""

    def __init__(self, **_: Any) -> None:
        pass

    def __enter__(self) -> "Pool":
        return self

    def __exit__(self, *_: Any) -> None:
        pass

    def submit(self, call: Any, *args: Any) -> Any:
        done: Future[Any] = Future()
        done.set_result(call(*args))
        return done


def test_a_proof_keeps_each_row_and_a_rerun_resends_the_rest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sent = proved_campaign(tmp_path, monkeypatch)
    monkeypatch.setattr(corpus, "ProcessPoolExecutor", Pool)
    row = {"label": "a", "same_bytes": True, "same_reads": True, "same_verdicts": True}
    (tmp_path / "t").mkdir()
    (tmp_path / "t/proven.jsonl").write_text(json.dumps(row) + "\n")
    monkeypatch.setattr(corpus, "proven", lambda *_: {**row, "label": "b"})
    result = corpus.prove(Api(), "t", "head")  # type: ignore[arg-type]
    assert sent == ["b"]
    assert result["cases"] == result["same_reads"] == 2


def test_a_case_that_cannot_be_read_is_written_down_and_tried_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sent = proved_campaign(tmp_path, monkeypatch)
    monkeypatch.setattr(corpus, "ProcessPoolExecutor", Pool)

    def refused(*_: Any) -> dict[str, Any]:
        raise ValueError("no such read")

    monkeypatch.setattr(corpus, "proven", refused)
    result = corpus.prove(Api(), "t", "head")  # type: ignore[arg-type]
    assert result["not_read"] == ["a", "b"]
    monkeypatch.setattr(
        corpus,
        "proven",
        lambda _, __, row, ___: {
            **row,
            "same_bytes": True,
            "same_reads": True,
            "same_verdicts": None,
        },
    )
    assert corpus.prove(Api(), "t", "head")["not_read"] == []  # type: ignore[arg-type]
    assert sent == ["a", "b", "a", "b"]
