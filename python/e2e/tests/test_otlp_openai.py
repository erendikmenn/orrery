"""A real LLM call through OpenRouter, traced by the OpenTelemetry OpenAI
instrumentation (opentelemetry-instrumentation-openai-v2, latest GenAI
semantic conventions) and exported to orrery over OTLP/HTTP
(docs/architecture.md section 5.2; ADR 0008).

The instrumentation patches the openai package for the whole process, so
it runs in a child process, which prints the ids of the spans it
exported. Skips without ``OPENROUTER_API_KEY``. One call of a few tokens.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
import uuid

import pytest

from orrery_e2e import OPENROUTER_BASE_URL, api, llm_model, otlp
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]

TRACED_CALL = textwrap.dedent(
    """
    import json, os, sys

    from openai import OpenAI
    from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
    from opentelemetry.instrumentation.openai_v2 import OpenAIInstrumentor

    from orrery_e2e import otlp

    endpoint, project, base_url, model = sys.argv[1:5]
    provider, memory = otlp.provider(
        OTLPSpanExporter(
            endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": project}
        ),
        "e2e-openai-v2",
    )
    OpenAIInstrumentor().instrument(tracer_provider=provider)
    client = OpenAI(base_url=base_url, api_key=os.environ["OPENROUTER_API_KEY"])
    tracer = provider.get_tracer("orrery-e2e")
    with tracer.start_as_current_span("ask"):
        client.chat.completions.create(
            model=model,
            messages=[
                {"role": "system", "content": "Answer in one word."},
                {"role": "user", "content": "Reply with the single word: ok"},
            ],
            max_tokens=5,
        )
    provider.shutdown()
    for span in memory.get_finished_spans():
        context = span.get_span_context()
        print(json.dumps({
            "name": span.name, "trace_id": context.trace_id, "span_id": context.span_id,
        }))
    """
)


def test_an_instrumented_openrouter_call_reads_back_normalized(
    orrery_endpoint: str, openrouter_api_key: str
) -> None:
    project = ls.unique_project("otlp-openai")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("LANGSMITH_", "OTEL_"))}
    env["OPENROUTER_API_KEY"] = openrouter_api_key
    env["OTEL_SEMCONV_STABILITY_OPT_IN"] = "gen_ai_latest_experimental"
    env["OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT"] = "SPAN_ONLY"
    result = subprocess.run(
        [
            sys.executable,
            "-c",
            TRACED_CALL,
            orrery_endpoint,
            project,
            OPENROUTER_BASE_URL,
            llm_model(),
        ],
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert result.returncode == 0, result.stderr[-2000:]
    spans = {}
    for line in result.stdout.splitlines():
        span = json.loads(line)
        spans[span["name"]] = otlp.run_id(span["trace_id"], span["span_id"])
    root_id: uuid.UUID = spans.pop("ask")
    (chat_name, chat_id), *_ = spans.items()

    client = ls.client(orrery_endpoint)
    root = client.read_run(root_id)
    chat = client.read_run(chat_id)
    assert chat.name == chat_name
    assert chat.parent_run_id == root_id
    assert chat.dotted_order.startswith(root.dotted_order + ".")
    assert chat.session_id == root.session_id
    assert chat.run_type == "llm"
    assert chat.status == "success"
    # The normalized model, tokens and messages.
    assert chat.extra is not None
    assert chat.extra["metadata"]["ls_model_name"] == llm_model()
    assert chat.prompt_tokens is not None
    assert chat.prompt_tokens > 0
    assert chat.completion_tokens is not None
    assert chat.completion_tokens > 0
    assert chat.total_tokens == chat.prompt_tokens + chat.completion_tokens
    messages = chat.inputs["messages"]
    assert [m["role"] for m in messages] == ["system", "user"]
    assert messages[1]["parts"][0]["content"] == "Reply with the single word: ok"
    assert chat.outputs is not None
    answer = chat.outputs["messages"][0]
    assert answer["role"] == "assistant"
    assert answer["parts"][0]["content"]
    stored = api.run(orrery_endpoint, chat_id)
    assert stored["model"] == llm_model()
    assert stored["provider"]
    assert stored["total_tokens"] == chat.total_tokens
    assert stored["attributes"]["span"]["gen_ai.operation.name"] == "chat"
