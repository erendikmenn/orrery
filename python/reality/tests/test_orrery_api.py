"""A read past its deadline is asked again, and what stays refused is reported as refused."""

import json
from pathlib import Path

import httpx
import pytest

from orrery_reality import orrery_api


def client(statuses: list[int], asked: list[str]) -> httpx.Client:
    def answer(request: httpx.Request) -> httpx.Response:
        asked.append(request.url.path)
        return httpx.Response(statuses.pop(0), json={})

    inner = httpx.MockTransport(answer)
    return httpx.Client(base_url="http://s", transport=orrery_api.Patient(inner))


@pytest.fixture
def waits(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setattr(orrery_api, "RETRIES", tmp_path / "state" / "retries.jsonl")
    monkeypatch.setattr(orrery_api.time, "sleep", lambda _: None)
    return tmp_path / "state" / "retries.jsonl"


def test_a_read_past_its_deadline_is_asked_again_and_written_down(waits: Path) -> None:
    asked: list[str] = []
    assert client([503, 503, 200], asked).get("/run").status_code == 200
    assert asked == ["/run", "/run", "/run"]
    rows = [json.loads(line) for line in waits.read_text().splitlines()]
    assert [(row["path"], row["wait_s"]) for row in rows] == [("/run", 1.0), ("/run", 2.0)]


def test_a_read_that_stays_refused_comes_back_refused(waits: Path) -> None:
    asked: list[str] = []
    statuses = [503] * (len(orrery_api.RETRY_WAITS_S) + 1)
    assert client(statuses, asked).get("/run").status_code == 503
    assert len(asked) == len(orrery_api.RETRY_WAITS_S) + 1


def test_any_other_answer_is_not_asked_again(waits: Path) -> None:
    asked: list[str] = []
    assert client([404], asked).get("/run").status_code == 404
    assert len(asked) == 1
    assert not waits.exists()
