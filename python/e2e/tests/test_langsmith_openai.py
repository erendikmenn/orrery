"""Real LLM calls through OpenRouter, traced with langsmith's wrap_openai
(docs/contracts/langsmith-compat.md section 12, test 1; ADR 0008): one
plain, one streamed.

Skip without ``OPENROUTER_API_KEY``. Each call is a few tokens.
"""

from __future__ import annotations

import datetime
import os
import uuid

import pytest
from langsmith import traceable, tracing_context
from langsmith.wrappers import wrap_openai
from openai import OpenAI

from orrery_e2e import DEFAULT_LLM_MODEL, OPENROUTER_BASE_URL, api, llm_model
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]


def test_a_wrapped_openrouter_call_reads_back_with_model_and_usage(
    orrery_endpoint: str, openrouter_api_key: None
) -> None:
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("openrouter")
    openai = wrap_openai(
        OpenAI(base_url=OPENROUTER_BASE_URL, api_key=os.environ["OPENROUTER_API_KEY"])
    )
    root_id, llm_id = uuid.uuid4(), uuid.uuid4()

    @traceable(name="ask")
    def ask() -> str:
        response = openai.chat.completions.create(
            model=llm_model(),
            messages=[{"role": "user", "content": "Reply with the single word: ok"}],
            max_tokens=5,
            langsmith_extra={"run_id": llm_id},
        )
        return response.choices[0].message.content or ""

    with tracing_context(enabled=True, client=client, project_name=project):
        ask(langsmith_extra={"run_id": root_id})
    client.flush()

    root = client.read_run(root_id)
    llm = client.read_run(llm_id)
    assert root.run_type == "chain"
    assert root.status == "success"
    assert llm.run_type == "llm"
    assert llm.status == "success"
    assert llm.trace_id == root_id
    assert llm.parent_run_id == root_id
    assert llm.dotted_order.startswith(root.dotted_order + ".")
    assert llm.extra is not None
    assert llm.extra["metadata"]["ls_model_name"] == llm_model()
    assert llm.inputs["messages"][0]["content"] == "Reply with the single word: ok"
    assert llm.prompt_tokens is not None
    assert llm.prompt_tokens > 0
    assert llm.completion_tokens is not None
    assert llm.completion_tokens > 0
    assert llm.total_tokens == llm.prompt_tokens + llm.completion_tokens
    stored = api.run(orrery_endpoint, llm_id)
    assert stored["model"] == llm_model()
    assert stored["total_tokens"] == llm.total_tokens
    assert stored["usage_details"]["input_tokens"] == llm.prompt_tokens
    if llm_model() == DEFAULT_LLM_MODEL:
        # Priced at ingest from the built-in prices (OpenRouter's name
        # through the OpenAI client, provider "openai"): $0.10 per million
        # input tokens, $0.50 per million output tokens.
        expected = (llm.prompt_tokens * 0.1 + llm.completion_tokens * 0.5) / 1e6
        assert llm.total_cost is not None
        assert float(llm.total_cost) == pytest.approx(expected, abs=1e-9)
        assert float(llm.prompt_cost or 0) == pytest.approx(llm.prompt_tokens * 0.1 / 1e6, abs=1e-9)
        assert stored["total_cost"] == pytest.approx(expected, abs=1e-9)
    # The root reports its trace's totals (LangSmith's rollup), through
    # the SDK and the orrery API alike.
    assert root.total_tokens == llm.total_tokens
    assert root.prompt_tokens == llm.prompt_tokens
    stored_root = api.run(orrery_endpoint, root_id)
    assert stored_root["total_tokens"] == llm.total_tokens
    assert stored_root["total_cost"] == stored["total_cost"]
    # The root's own reported usage (none) is not its rollup.
    assert stored_root["usage_details"] is None
    tree = api.trace(orrery_endpoint, root_id)
    assert [r["id"] for r in tree["runs"]] == [str(root_id), str(llm_id)]
    assert tree["total_tokens"] == llm.total_tokens


def test_a_streamed_openrouter_call_records_its_first_token(
    orrery_endpoint: str, openrouter_api_key: None
) -> None:
    client = ls.client(orrery_endpoint)
    project = ls.unique_project("openrouter-stream")
    openai = wrap_openai(
        OpenAI(base_url=OPENROUTER_BASE_URL, api_key=os.environ["OPENROUTER_API_KEY"])
    )
    root_id, llm_id = uuid.uuid4(), uuid.uuid4()

    @traceable(name="ask-streaming")
    def ask() -> str:
        stream = openai.chat.completions.create(
            model=llm_model(),
            messages=[{"role": "user", "content": "Reply with the single word: ok"}],
            max_tokens=5,
            stream=True,
            stream_options={"include_usage": True},
            langsmith_extra={"run_id": llm_id},
        )
        return "".join(chunk.choices[0].delta.content or "" for chunk in stream if chunk.choices)

    started = datetime.datetime.now(datetime.UTC)
    with tracing_context(enabled=True, client=client, project_name=project):
        ask(langsmith_extra={"run_id": root_id})
    client.flush()

    # The wrapper records the first streamed token as a `new_token`
    # event; orrery derives the run's first_token_time from it.
    llm = client.read_run(llm_id)
    assert llm.status == "success"
    assert llm.first_token_time is not None
    assert llm.start_time <= llm.first_token_time <= llm.end_time
    stored = api.run(orrery_endpoint, llm_id)
    assert stored["first_token_time"] is not None
    assert stored["total_tokens"] == llm.total_tokens

    # The project's statistics over every run report the time to first
    # token of the streamed call.
    now = datetime.datetime.now(datetime.UTC)
    stats = api.get(
        orrery_endpoint,
        f"/projects/{stored['project_id']}/stats",
        **{
            "from": (started - datetime.timedelta(minutes=5)).isoformat(),
            "to": (now + datetime.timedelta(minutes=5)).isoformat(),
            "root_only": "false",
        },
    )
    first_token_ms = stats["totals"]["first_token_p50_ms"]
    assert first_token_ms is not None
    assert first_token_ms > 0
    expected = (llm.first_token_time - llm.start_time).total_seconds() * 1000
    assert first_token_ms == pytest.approx(expected, abs=1)
