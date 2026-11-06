"""A parent process that owns a trace and a child process that does the work in it."""

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import langsmith
from langsmith.run_trees import RunTree
from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import Span, TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.trace.propagation.tracecontext import TraceContextTextMapPropagator

from .adapters import Emitted, _moment, _ns, _run_id
from .transcript import RunRecord

PARENT = "orchestrator"
MARGIN_US = 1000


def _child(arguments: list[str], extra: dict[str, str]) -> Emitted:
    """A real second process. Its Python comes from this environment, its ids from the wire."""
    done = subprocess.run(
        [sys.executable, "-m", "orrery_reality.child", *arguments],
        env={**os.environ, **extra},
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    if done.returncode != 0:
        raise RuntimeError(f"child process failed: {done.stderr[-2000:]}")
    return Emitted(**json.loads(done.stdout.strip().splitlines()[-1]))


def _tracer(endpoint: str, project: str, workspace: str, service: str) -> TracerProvider:
    provider = TracerProvider(resource=Resource.create({"service.name": service}))
    exporter = OTLPSpanExporter(
        endpoint=endpoint + "/v1/traces",
        headers={"Langsmith-Project": project, "x-workspace-id": workspace},
    )
    provider.add_span_processor(BatchSpanProcessor(exporter))
    return provider


def traceparent_of(span: Span) -> str:
    carrier: dict[str, str] = {}
    TraceContextTextMapPropagator().inject(carrier, trace.set_span_in_context(span))
    return carrier["traceparent"]


def emit_langsmith(
    run: RunRecord, record: Path, endpoint: str, project: str, project_id: str, workspace: str
) -> tuple[Emitted, str]:
    """The parent posts its run, the child joins by headers, and the parent ends last."""
    client = langsmith.Client(api_url=endpoint + "/langsmith", api_key=None, workspace_id=workspace)
    parent = RunTree(
        name=PARENT,
        run_type="chain",
        inputs={"prompt": run.prompt},
        start_time=_moment(run.started_us - MARGIN_US),
        project_name=project,
        ls_client=client,
        tags=["orrery-reality", "parent-process"],
    )
    parent.post()
    arguments = ["langsmith", str(record), endpoint, project, project_id, workspace]
    emitted = _child(arguments, {"ORRERY_PARENT_HEADERS": json.dumps(parent.to_headers())})
    parent.end(outputs={"final_text": run.final_text}, end_time=_moment(run.ended_us + MARGIN_US))
    parent.patch()
    client.flush()
    client.cleanup()
    return emitted, str(parent.id)


def emit_otel(
    run: RunRecord, record: Path, endpoint: str, project: str, project_id: str, workspace: str
) -> tuple[Emitted, str]:
    provider = _tracer(endpoint, project, workspace, "orrery-reality-parent")
    span = provider.get_tracer("orrery_reality").start_span(
        PARENT,
        start_time=_ns(run.started_us - MARGIN_US),
        attributes={
            "langsmith.trace.session_id": project_id,
            "gen_ai.operation.name": "invoke_agent",
            "gen_ai.agent.name": PARENT,
            "gen_ai.input.messages": json.dumps(
                [{"role": "user", "content": run.prompt}], ensure_ascii=False
            ),
            "gen_ai.output.messages": json.dumps(
                [{"role": "assistant", "content": run.final_text}], ensure_ascii=False
            ),
        },
    )
    assert isinstance(span, Span)
    arguments = ["otel", str(record), endpoint, project, project_id, workspace]
    emitted = _child(arguments, {"TRACEPARENT": traceparent_of(span)})
    span.end(end_time=_ns(run.ended_us + MARGIN_US))
    provider.force_flush()
    provider.shutdown()
    return emitted, _run_id(span)


class NativeParent:
    """A parent span that is open while a CLI runs with its id in TRACEPARENT."""

    def __init__(self, endpoint: str, project: str, project_id: str, workspace: str) -> None:
        self.provider = _tracer(endpoint, project, workspace, "orrery-reality-parent")
        span = self.provider.get_tracer("orrery_reality").start_span(
            PARENT,
            attributes={
                "langsmith.trace.session_id": project_id,
                "gen_ai.operation.name": "invoke_agent",
                "gen_ai.agent.name": PARENT,
            },
        )
        assert isinstance(span, Span)
        self.span = span

    @property
    def environment(self) -> dict[str, str]:
        return {"TRACEPARENT": traceparent_of(self.span)}

    def end(self) -> dict[str, Any]:
        self.span.end()
        self.provider.force_flush()
        self.provider.shutdown()
        context = self.span.get_span_context()
        return {"trace_id": f"{context.trace_id:032x}", "span_id": f"{context.span_id:016x}"}
