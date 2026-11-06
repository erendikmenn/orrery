"""D1: real SDK round trips retain numeric evidence beyond binary64 and UInt64."""

from __future__ import annotations

import datetime
import uuid

import pytest

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = [pytest.mark.e2e, pytest.mark.filterwarnings("ignore::DeprecationWarning")]


@pytest.mark.parametrize("batch", [False, True], ids=["single", "batched"])
def test_sdk_preserves_large_integer_run_and_example_payloads(
    orrery_endpoint: str, batch: bool
) -> None:
    client = ls.client(orrery_endpoint, auto_batch_tracing=batch)
    name = ls.unique_project("exact-numbers")
    project = client.create_project(name)
    dataset = client.create_dataset(ls.unique_project("exact-number-examples"))
    payload = {"big": 18446744073709551617, "float": 1.0, "negative_zero": -0.0}
    run_id = uuid.uuid4()
    start = datetime.datetime.now(datetime.UTC)
    try:
        client.create_run(
            "numeric",
            payload,
            "chain",
            id=run_id,
            trace_id=run_id,
            dotted_order=ls.dotted_order_segment(start, run_id),
            start_time=start,
            project_name=name,
        )
        client.flush()
        assert client.read_run(run_id).inputs == payload
        assert api.run(orrery_endpoint, run_id)["inputs"]["value"] == payload
        page = api.post(
            orrery_endpoint,
            "/runs/query",
            {
                "project_ids": [str(project.id)],
                "time_range": {
                    "from": (start - datetime.timedelta(seconds=1)).isoformat(),
                    "to": (start + datetime.timedelta(seconds=1)).isoformat(),
                },
            },
        )
        assert page["items"][0]["inputs_preview"] == (
            '{"big":18446744073709551617,"float":1.0,"negative_zero":-0.0}'
        )
        example = client.create_example(inputs=payload, outputs=payload, dataset_id=dataset.id)
        read = client.read_example(example.id)
        assert read.inputs == payload
        assert read.outputs == payload
    finally:
        client.delete_project(project_id=project.id)
        client.delete_dataset(dataset_id=dataset.id)
        client.close()
