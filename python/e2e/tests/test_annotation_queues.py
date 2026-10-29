"""Native and Python-SDK annotation flows with authentication and feedback."""

from __future__ import annotations

import datetime as dt
import os
import uuid
from typing import Any

import langsmith
import pytest
from langsmith.utils import LangSmithError

from orrery_e2e import api

pytestmark = [pytest.mark.e2e, pytest.mark.usefixtures("auth_orrery")]


def _call(endpoint: str, method: str, path: str, body: Any = None) -> Any:
    __tracebackhide__ = True
    if method == "GET":
        return api.get(endpoint, path, key=os.environ["ORRERY_E2E_API_KEY"])
    if method == "DELETE":
        return api.delete(endpoint, path, key=os.environ["ORRERY_E2E_API_KEY"])
    return api.post(endpoint, path, body, key=os.environ["ORRERY_E2E_API_KEY"])


@langsmith.traceable(name="review-target")
def _target(question: str) -> dict[str, str]:
    return {"answer": question.upper()}


def _client() -> langsmith.Client:
    __tracebackhide__ = True
    return langsmith.Client(
        api_url=f"{os.environ['ORRERY_E2E_AUTH_ENDPOINT']}/langsmith",
        api_key=os.environ["ORRERY_E2E_API_KEY"],
    )


def _runs(client: langsmith.Client, name: str, count: int = 1) -> list:
    ids = [uuid.uuid4() for _ in range(count)]
    with langsmith.tracing_context(enabled=True, client=client, project_name=name):
        for run_id in ids:
            _target("yes", langsmith_extra={"run_id": run_id})
    client.flush()
    return [client.read_run(run_id) for run_id in ids]


def test_native_annotation_queue_filters_reserves_submits_and_skips() -> None:
    endpoint = os.environ["ORRERY_E2E_AUTH_ENDPOINT"]
    client = _client()
    suffix = uuid.uuid4().hex[:12]
    cleanup: list[str] = []
    try:
        runs = _runs(client, f"native-review-{suffix}", 2)
        cleanup.append(f"/projects/{runs[0].session_id}")
        key = f"review-{suffix}"
        api.put(
            endpoint,
            f"/feedback-configs/{key}",
            {"config": {"type": "continuous", "min": 0, "max": 1}},
            key=os.environ["ORRERY_E2E_API_KEY"],
        )
        cleanup.append(f"/feedback-configs/{key}")
        queue = _call(
            endpoint,
            "POST",
            "/annotation-queues",
            {
                "name": f"native-{suffix}",
                "rubric_instructions": "Check the answer",
                "rubric_items": [{"feedback_key": key, "is_required": True}],
            },
        )
        base = f"/annotation-queues/{queue['id']}"
        cleanup.append(base)
        now = dt.datetime.now(dt.UTC)
        added = _call(
            endpoint,
            "POST",
            f"{base}/items",
            {
                "run_filter": {
                    "project_ids": [str(runs[0].session_id)],
                    "time_range": {
                        "from": (now - dt.timedelta(minutes=1)).isoformat(),
                        "to": (now + dt.timedelta(seconds=1)).isoformat(),
                    },
                    "root_only": True,
                }
            },
        )
        assert len(added["items"]) == 2
        alice = _call(endpoint, "POST", f"{base}/items/next", {"reviewer": "Alice"})
        bob = _call(endpoint, "POST", f"{base}/items/next", {"reviewer": "Bob"})
        assert alice["id"] != bob["id"]
        assert (
            _call(endpoint, "POST", f"{base}/items/next", {"reviewer": "Alice"})["id"]
            == alice["id"]
        )
        review = _call(
            endpoint,
            "POST",
            f"{base}/items/{alice['id']}/submit",
            {"status": "completed", "reviewer": "Alice", "scores": [{"key": key, "score": True}]},
        )
        _call(
            endpoint,
            "POST",
            f"{base}/items/{bob['id']}/submit",
            {"status": "skipped", "reviewer": "Bob"},
        )
        feedback = client.read_feedback(review["feedback"][0]["id"])
        assert feedback.score is True
        assert feedback.feedback_source is not None
        assert feedback.feedback_source.type == "app"
        assert feedback.feedback_source.user_name == "Alice"
        assert feedback.feedback_source.metadata["queue_id"] == queue["id"]
        assert _call(endpoint, "GET", base)["item_counts"] == {
            "pending": 0,
            "completed": 1,
            "skipped": 1,
            "reserved": 0,
        }
    finally:
        for path in reversed(cleanup):
            _call(endpoint, "DELETE", path)
        client.close()


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
def test_python_sdk_annotation_and_feedback_config_methods() -> None:
    endpoint = os.environ["ORRERY_E2E_AUTH_ENDPOINT"]
    client = _client()
    suffix = uuid.uuid4().hex[:12]
    cleanup: list[str] = []
    try:
        [run] = _runs(client, f"sdk-review-{suffix}")
        cleanup.append(f"/projects/{run.session_id}")
        key = f"sdk-review-{suffix}"
        config = {"type": "continuous", "min": 0, "max": 1}
        stored = client.create_feedback_config(key, feedback_config=config)
        cleanup.append(f"/feedback-configs/{key}")
        assert stored.is_enforced
        assert client.create_feedback_config(key, feedback_config=config) == stored
        with pytest.raises(LangSmithError, match=r"400|different feedback config"):
            client.create_feedback_config(
                key, feedback_config={"type": "continuous", "min": 0, "max": 2}
            )
        assert client.update_feedback_config(key, is_lower_score_better=True).is_lower_score_better
        assert [c.feedback_key for c in client.list_feedback_configs(feedback_key=[key])] == [key]
        queue = client.create_annotation_queue(
            name=f"sdk-{suffix}",
            rubric_instructions="Check correctness",
            rubric_items=[
                {"feedback_key": key, "description": "One for correct", "is_required": True}
            ],
        )
        base = f"/annotation-queues/{queue.id}"
        cleanup.append(base)
        with pytest.raises(LangSmithError, match=r"409|conflict"):
            client.delete_feedback_config(key)
        assert client.read_annotation_queue(queue.id).rubric_instructions == "Check correctness"
        assert [q.id for q in client.list_annotation_queues(queue_ids=[queue.id])] == [queue.id]
        client.update_annotation_queue(queue.id, description="updated")
        assert client.read_annotation_queue(queue.id).description == "updated"
        client.add_runs_to_annotation_queue(queue.id, run_ids=[run.id])
        client.add_runs_to_annotation_queue(
            queue.id,
            runs=[{"run_id": run.id, "session_id": run.session_id, "start_time": run.start_time}],
        )
        assert [r.id for r in client.list_runs_from_annotation_queue(queue.id)] == [run.id]
        assert client.get_run_from_annotation_queue(queue.id, index=0).id == run.id
        reserved = _call(endpoint, "POST", f"{base}/items/next", {"reviewer": "Python reviewer"})
        _call(
            endpoint,
            "POST",
            f"{base}/items/{reserved['id']}/submit",
            {
                "status": "completed",
                "reviewer": "Python reviewer",
                "scores": [{"key": key, "score": 1}],
            },
        )
        assert [
            r.id for r in client.list_runs_from_annotation_queue(queue.id, status="completed")
        ] == [run.id]
        [feedback] = list(client.list_feedback(run_ids=[run.id], feedback_key=[key]))
        assert feedback.feedback_source is not None
        assert feedback.feedback_source.user_name == "Python reviewer"
        client.delete_run_from_annotation_queue(queue.id, run_id=run.id)
        assert not list(client.list_runs_from_annotation_queue(queue.id))
        client.delete_annotation_queue(queue.id)
        cleanup.remove(base)
        client.delete_feedback_config(key)
        cleanup.remove(f"/feedback-configs/{key}")
    finally:
        for path in reversed(cleanup):
            _call(endpoint, "DELETE", path)
        client.close()
