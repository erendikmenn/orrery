"""B-2 real SDK failure paths preserve traces, children and streamed outputs."""

from __future__ import annotations

import asyncio
import datetime as dt
import uuid
from collections.abc import AsyncIterator
from contextlib import closing
from typing import Any

import pytest
from langsmith import traceable, tracing_context

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize("wire", ["multipart", "batch"])
def test_acceptance_sync_trace_failure_preserves_successful_child(
    orrery_endpoint: str, wire: str
) -> None:
    with closing(ls.client(orrery_endpoint)) as probe:
        info = probe.info.model_dump()
    info["batch_ingest_config"]["use_multipart_endpoint"] = wire == "multipart"
    project = ls.unique_project("sdk-error")
    parent_id, child_id = uuid.uuid4(), uuid.uuid4()

    @traceable(name="acceptance-child", run_type="llm")
    def child() -> dict[str, Any]:
        return {"text": "ok", "usage_metadata": {"input_tokens": 2, "output_tokens": 1}}

    @traceable(name="acceptance-parent")
    def parent() -> None:
        child(langsmith_extra={"run_id": child_id})
        raise ValueError("deliberate-parent-failure")

    with closing(ls.client(orrery_endpoint, info=info)) as client:
        with (
            tracing_context(enabled=True, client=client, project_name=project),
            pytest.raises(ValueError, match="deliberate-parent-failure"),
        ):
            parent(langsmith_extra={"run_id": parent_id})
        client.flush()
        root = client.read_run(parent_id)
        leaf = client.read_run(child_id)
        assert root.status == "error"
        assert root.error is not None
        assert "deliberate-parent-failure" in root.error
        assert root.end_time is not None
        assert leaf.status == "success"
        assert leaf.outputs is not None
        assert leaf.outputs["text"] == "ok"
        assert leaf.parent_run_id == root.id
        assert leaf.trace_id == root.trace_id
        assert leaf.total_tokens == root.total_tokens == 3
        assert {row.id for row in client.list_runs(project_name=project)} == {parent_id, child_id}
        stored = api.run(orrery_endpoint, parent_id)
        assert stored["status"] == "error"
        assert stored["total_tokens"] == 3
        assert "deliberate-parent-failure" in api.value(stored, "error")
        stored_child = api.run(orrery_endpoint, child_id)
        assert stored_child["status"] == "success"
        assert api.value(stored_child, "outputs")["text"] == "ok"


@pytest.mark.parametrize("fails", [False, True])
def test_acceptance_async_generator_completion_and_failure(
    orrery_endpoint: str, fails: bool
) -> None:
    project = ls.unique_project("sdk-stream")
    run_id = uuid.uuid4()

    @traceable(name="acceptance-stream", run_type="llm", reduce_fn=lambda chunks: "".join(chunks))
    async def stream() -> AsyncIterator[str]:
        yield "a"
        await asyncio.sleep(0)
        yield "b"
        if fails:
            raise ValueError("deliberate-stream-failure")

    async def consume() -> list[str]:
        output = []

        async def collect() -> None:
            async for token in stream(langsmith_extra={"run_id": run_id}):
                output.append(token)

        if fails:
            with pytest.raises(ValueError, match="deliberate-stream-failure"):
                await collect()
        else:
            await collect()
        return output

    with closing(ls.client(orrery_endpoint)) as client:
        with tracing_context(enabled=True, client=client, project_name=project):
            assert asyncio.run(consume()) == ["a", "b"]
        client.flush()
        stored = client.read_run(run_id)
        assert stored.status == ("error" if fails else "success")
        assert stored.outputs == {"output": "ab"}
        assert stored.end_time is not None
        assert stored.first_token_time is not None
        assert stored.start_time <= stored.first_token_time <= stored.end_time
        assert stored.events is not None
        # This SDK version emits only the first token event.
        tokens = [event for event in stored.events if event["name"] == "new_token"]
        assert len(tokens) == 1
        assert dt.datetime.fromisoformat(tokens[0]["time"]) == stored.first_token_time
        if fails:
            assert stored.error is not None
            assert "deliberate-stream-failure" in stored.error
        else:
            assert stored.error is None
        native = api.run(orrery_endpoint, run_id)
        assert native["status"] == stored.status
        assert api.value(native, "outputs") == stored.outputs
        assert native["first_token_time"] is not None
        assert [row.id for row in client.list_runs(project_name=project)] == [run_id]
