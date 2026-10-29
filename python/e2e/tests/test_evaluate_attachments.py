"""Contract 10: evaluate downloads example attachments with authentication on."""

from __future__ import annotations

import os
import uuid
from typing import Any

import pytest
from langsmith import Client, evaluate

pytestmark = [pytest.mark.e2e, pytest.mark.usefixtures("auth_orrery")]


def _client() -> Client:
    __tracebackhide__ = True
    return Client(
        api_url=f"{os.environ['ORRERY_E2E_AUTH_ENDPOINT']}/langsmith",
        api_key=os.environ["ORRERY_E2E_API_KEY"],
    )


def test_evaluate_reads_authenticated_attachments_for_each_repetition() -> None:
    client = _client()
    dataset = client.create_dataset(f"evaluate-attachments-{uuid.uuid4().hex[:12]}")
    data = bytes((i * 31 + 7) % 256 for i in range(70_000))
    experiment_name = None
    try:
        created = client.create_examples(
            dataset_id=dataset.id,
            examples=[
                {
                    "inputs": {"question": "size"},
                    "attachments": {"note": ("application/octet-stream", data)},
                }
            ],
        )
        example_id = uuid.UUID(str(created["example_ids"][0]))

        # Python 0.14.13 detects the attachments parameter automatically; it
        # does not expose JS's includeAttachments option on evaluate().
        def target(inputs: dict, attachments: dict[str, Any]) -> dict[str, int]:
            assert inputs == {"question": "size"}
            contents = attachments["note"]["reader"].read()
            assert contents == data
            return {"byte_count": len(contents)}

        results = evaluate(
            target,
            data=dataset.name,
            client=client,
            num_repetitions=2,
            # The pinned SDK shares a reader across repetitions and rewinds
            # it after each target; concurrent reads can see an exhausted stream.
            max_concurrency=1,
            experiment_prefix="authenticated-attachments",
        )
        experiment_name = results.experiment_name
        rows = list(results)
        assert len(rows) == 2
        assert all(row["run"].error is None for row in rows)
        client.flush()
        runs = list(client.list_runs(project_name=experiment_name, is_root=True))
        assert len(runs) == 2
        assert all(run.reference_example_id == example_id for run in runs)
        assert all(run.outputs == {"byte_count": len(data)} for run in runs)
    finally:
        if experiment_name is not None:
            client.delete_project(project_name=experiment_name)
        client.delete_dataset(dataset_id=dataset.id)
        client.close()
