"""Native runner through the supervised worker and real OpenRouter calls."""

from __future__ import annotations

import os
import time
import uuid
from typing import Any

import langsmith
import pytest

from orrery_e2e import OPENROUTER_BASE_URL, api, llm_model

pytestmark = pytest.mark.e2e


def _post(endpoint: str, path: str, body: Any) -> Any:
    __tracebackhide__ = True
    return api.post(endpoint, path, body, key=os.environ["ORRERY_E2E_API_KEY"])


def _get(endpoint: str, path: str, **params: str) -> Any:
    __tracebackhide__ = True
    return api.get(endpoint, path, key=os.environ["ORRERY_E2E_API_KEY"], **params)


def _delete(endpoint: str, path: str) -> None:
    __tracebackhide__ = True
    api.delete(endpoint, path, key=os.environ["ORRERY_E2E_API_KEY"])


@pytest.mark.usefixtures("auth_orrery", "openrouter_api_key")
def test_runner_executes_three_examples_and_keeps_direct_and_rule_evaluations_independent() -> None:
    endpoint = os.environ["ORRERY_E2E_AUTH_ENDPOINT"].rstrip("/")
    client = langsmith.Client(
        api_url=f"{endpoint}/langsmith", api_key=os.environ["ORRERY_E2E_API_KEY"]
    )
    suffix = uuid.uuid4().hex[:12]
    cleanup: list[str] = []
    try:
        credential = _post(
            endpoint,
            "/provider-credentials",
            {
                "name": f"runner-{suffix}",
                "base_url": OPENROUTER_BASE_URL,
                "api_key": os.environ["OPENROUTER_API_KEY"],
            },
        )["id"]
        cleanup.append(f"/provider-credentials/{credential}")
        judge = _post(
            endpoint,
            "/evaluators",
            {
                "name": f"runner-judge-{suffix}",
                "kind": "llm_judge",
                "provider_credential_id": credential,
                "config": {
                    "model": llm_model(),
                    "max_tokens": 64,
                    "temperature": 0,
                    "messages": [
                        {
                            "role": "user",
                            "content": "Does this answer equal OK? Answer: {{outputs.output}}",
                        }
                    ],
                    "output_schema": {
                        "type": "object",
                        "properties": {"correct": {"type": "boolean"}},
                    },
                },
            },
        )["id"]
        cleanup.append(f"/evaluators/{judge}")
        code = _post(
            endpoint,
            "/evaluators",
            {
                "name": f"runner-code-{suffix}",
                "kind": "code",
                "feedback_keys": ["nonempty"],
                "config": {
                    "source": (
                        "def evaluate(run, example):\n"
                        "    return {'key': 'nonempty', 'score': bool(run['outputs']['output'])}"
                    )
                },
            },
        )["id"]
        cleanup.append(f"/evaluators/{code}")
        dataset = client.create_dataset(f"runner-dataset-{suffix}")
        cleanup.append(f"/datasets/{dataset.id}")
        client.create_examples(
            dataset_id=dataset.id,
            examples=[
                {"inputs": {"q": f"Reply only OK. Item {i}."}, "outputs": {"answer": "OK"}}
                for i in range(3)
            ],
        )
        rule = _post(
            endpoint,
            "/evaluator-rules",
            {
                "name": f"runner-rule-{suffix}",
                "evaluator_id": code,
                "target_kind": "dataset",
                "dataset_id": str(dataset.id),
                "grace_seconds": 1,
            },
        )["id"]
        cleanup.append(f"/evaluator-rules/{rule}")
        experiment = _post(
            endpoint,
            "/experiments",
            {
                "name": f"runner-experiment-{suffix}",
                "dataset_id": str(dataset.id),
                "dataset_version": 1,
                "max_concurrency": 2,
                "evaluator_ids": [judge, code],
                "target": {
                    "kind": "chat_completion",
                    "provider_credential_id": credential,
                    "model": llm_model(),
                    "messages": [{"role": "user", "content": "{{inputs.q}}"}],
                    "max_tokens": 16,
                    "temperature": 0,
                },
            },
        )
        cleanup.append(f"/projects/{experiment['id']}")
        assert experiment["runner"] == "orrery"
        assert experiment["progress"]["planned_runs"] == 3
        deadline = time.monotonic() + 180
        while True:
            experiment = _get(endpoint, f"/experiments/{experiment['id']}")
            progress = experiment["progress"]
            assert progress["targets"]["queued"] + progress["targets"]["leased"] <= 2
            assert progress["targets"]["failed"] == 0
            assert progress["evaluations"]["failed"] == 0
            if progress["state"] == "finished":
                break
            assert time.monotonic() < deadline, "runner did not finish"
            time.sleep(0.25)
        assert progress["targets"]["succeeded"] == 3
        assert progress["evaluations"]["succeeded"] == 6
        assert progress["pending_runs"] == 0
        listed = _get(endpoint, "/experiments", dataset_id=str(dataset.id))
        assert listed["items"][0]["id"] == experiment["id"]
        while True:
            comparison = _post(
                endpoint, "/experiments/compare", {"experiment_ids": [experiment["id"]]}
            )
            rows = comparison["rows"]
            runs = [run for row in rows for run in row["results"][experiment["id"]]]
            if len(runs) == 3 and all(
                len(run["feedback"].get("nonempty", [])) == 2
                and len(run["feedback"].get("correct", [])) == 1
                for run in runs
            ):
                break
            assert time.monotonic() < deadline, "runner comparison or dataset rule feedback missing"
            time.sleep(0.5)
        assert all(run["status"] == "success" for run in runs)
        assert all(run["feedback"]["correct"][0]["score"] is True for run in runs)
        # Rule jobs do not alter the direct evaluation count, even after
        # deleting the rule clears its foreign key on historical jobs.
        _delete(endpoint, f"/evaluator-rules/{rule}")
        cleanup.remove(f"/evaluator-rules/{rule}")
        assert (
            _get(endpoint, f"/experiments/{experiment['id']}")["progress"]["evaluations"][
                "succeeded"
            ]
            == 6
        )
    finally:
        for path in reversed(cleanup):
            _delete(endpoint, path)
        client.close()
