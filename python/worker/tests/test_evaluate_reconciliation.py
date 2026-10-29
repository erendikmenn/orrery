"""A retry replaces the complete feedback set of its logical evaluation."""

from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from test_evaluate_run import JUDGE, LLM, RUN, Orrery, leased, run

from orrery_worker.jobs import FatalError

pytestmark = pytest.mark.anyio


class FeedbackOrrery(Orrery):
    def __init__(self) -> None:
        super().__init__(
            {
                **JUDGE,
                "kind": "code",
                "feedback_keys": ["kept", "absent"],
                "config": {
                    "source": "def evaluate(run, example):\n"
                    "    if run['outputs']['fail']:\n"
                    "        raise ValueError('first attempt')\n"
                    "    return {'key': 'kept', 'score': 1}\n"
                },
            }
        )
        self.fail = True
        self.live: dict[str, Any] = {}

    def handle(self, request: httpx.Request) -> httpx.Response:
        if request.url.path == f"/api/v1/runs/{RUN}/payloads/outputs":
            return httpx.Response(200, json={"fail": self.fail})
        if request.method == "DELETE" and request.url.path.startswith("/api/v1/feedback/"):
            self.live.pop(request.url.params["key"], None)
            return httpx.Response(204)
        response = super().handle(request)
        if request.method == "POST" and request.url.path == "/api/v1/feedback":
            body = json.loads(request.content)
            self.live[body["key"]] = body
        return response


async def test_success_removes_error_feedback_for_unreturned_keys() -> None:
    orrery = FeedbackOrrery()
    with pytest.raises(FatalError):
        await run(orrery, LLM(""), leased())
    assert set(orrery.live) == {"kept", "absent"}
    assert all(entry["extra"]["error"] for entry in orrery.live.values())
    orrery.fail = False
    await run(orrery, LLM(""), leased(attempt=2))
    assert set(orrery.live) == {"kept"}
    assert orrery.live["kept"]["score"] == 1
    assert not orrery.live["kept"]["extra"].get("error")


class RejectingFeedbackOrrery(FeedbackOrrery):
    def __init__(self) -> None:
        super().__init__()
        self.evaluator["feedback_keys"] = ["kept", "absent", "unwritten"]
        self.evaluator["config"] = {
            "source": "def evaluate(run, example):\n"
            "    return {'results': [{'key': 'kept', 'score': 1}, "
            "{'key': 'absent', 'score': 2}]}\n"
        }

    def handle(self, request: httpx.Request) -> httpx.Response:
        if (
            request.method == "POST"
            and request.url.path == "/api/v1/feedback"
            and json.loads(request.content).get("score") == 2
        ):
            return httpx.Response(400, json={"error": {"code": "invalid_request"}})
        return super().handle(request)


async def test_rejected_feedback_replaces_partial_successes_with_errors_for_every_key() -> None:
    orrery = RejectingFeedbackOrrery()
    with pytest.raises(FatalError, match="refused"):
        await run(orrery, LLM(""), leased())
    assert set(orrery.live) == {"kept", "absent", "unwritten"}
    for entry in orrery.live.values():
        assert entry["extra"]["error"] is True
        assert entry.get("score") is None
        assert entry.get("value") is None
    [batch] = orrery.batches
    assert batch["patch"][0]["outputs"]["outcome"] == "error"
    assert "error" in batch["post"][-1]
