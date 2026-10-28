"""Helpers for exporting OpenTelemetry spans to orrery.

Spans become runs whose ids follow orrery's OTel id mapping
(docs/contracts/data-model.md section 3.3): the trace id is the 16-byte
OTel trace id as a UUID, the run id is the 8-byte span id followed by the
last 8 bytes of the trace id.
"""

from __future__ import annotations

import uuid
from collections.abc import Sequence

from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import ReadableSpan, TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor, SpanExporter
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter


def run_id(trace_id: int, span_id: int) -> uuid.UUID:
    """The run id orrery gives the span ``span_id`` of trace ``trace_id``."""
    return uuid.UUID(bytes=span_id.to_bytes(8, "big") + trace_id.to_bytes(16, "big")[8:])


def trace_uuid(trace_id: int) -> uuid.UUID:
    """The trace id orrery gives an OTel trace."""
    return uuid.UUID(int=trace_id)


def span_run_id(span: ReadableSpan) -> uuid.UUID:
    """The run id of a finished span."""
    context = span.get_span_context()
    assert context is not None
    return run_id(context.trace_id, context.span_id)


def provider(exporter: SpanExporter, service: str) -> tuple[TracerProvider, InMemorySpanExporter]:
    """A tracer provider that exports every span at once to ``exporter``
    and keeps a copy in memory (to learn the ids the SDK chose)."""
    tracer_provider = TracerProvider(resource=Resource.create({"service.name": service}))
    tracer_provider.add_span_processor(SimpleSpanProcessor(exporter))
    memory = InMemorySpanExporter()
    tracer_provider.add_span_processor(SimpleSpanProcessor(memory))
    return tracer_provider, memory


def by_name(spans: Sequence[ReadableSpan]) -> dict[str, ReadableSpan]:
    """Finished spans by name (names are unique in the tests)."""
    return {span.name: span for span in spans}
