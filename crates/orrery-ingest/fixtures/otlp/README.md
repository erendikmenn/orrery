# Captured OTLP fixtures

Each file is one OTLP/JSON `ExportTraceServiceRequest` holding every span an
instrumentation exported for a tiny traced program. They were captured on
2026-10-28 by running the instrumentations unchanged (in a scratch directory,
outside this repository) against a local server that recorded their OTLP/HTTP
protobuf exports, then converting the protobuf to OTLP/JSON (hex ids, enums as
numbers, 64-bit integers as strings). The LLM calls went to OpenRouter
(`anthropic/claude-haiku-5.5`, `max_tokens` 5), except Ollama's, which went to
a local stand-in answering `/api/chat` like Ollama. The only edit is the path
of the capture script in one stack trace. The tests in
`src/otlp/fixtures.rs` decode and normalize them.

| File | Instrumentation (versions) | What the program did |
| --- | --- | --- |
| `gen-ai.json` | `opentelemetry-instrumentation-openai-v2` 2.4b0 with `opentelemetry-util-genai` 0.4b0, OpenTelemetry SDK 1.45.1, `OTEL_SEMCONV_STABILITY_OPT_IN=gen_ai_latest_experimental`, content capture `SPAN_ONLY` | an `invoke_agent` span (manual, with `gen_ai.conversation.id`) around an OpenAI chat call |
| `openinference.json` | `openinference-instrumentation-openai` 0.1.66 | an `AGENT` span with JSON `input.value`, a `TOOL` child, and an OpenAI chat call under `using_attributes` (session, user, metadata, tags) |
| `langfuse.json` | `langfuse` 5.0.4 (Python, OTel-based) with its OpenAI wrapper | `@observe` root, a `tool` observation and a generation, under `propagate_attributes` (session, user, tags, metadata) |
| `traceloop.json` | `traceloop-sdk` 0.62.4 with `opentelemetry-instrumentation-openai` 0.62.4 | a `@workflow` calling a `@task` that makes an OpenAI chat call, with association properties |
| `traceloop-ollama.json` | `traceloop-sdk` 0.62.4 with `opentelemetry-instrumentation-ollama` 0.62.4, `ollama` 0.6.3 | a `@workflow` making an Ollama chat call: the indexed `gen_ai.prompt.N.*` / `gen_ai.completion.N.*` form, `llm.request.type` and `llm.usage.total_tokens` |
| `langsmith.json` | `langsmith` 0.14.13 in OTel mode (`LANGSMITH_TRACING_MODE=otel`, the SDK's own tracer provider), sent to `/langsmith/otel/v1/traces` | `@traceable` pipeline with a tool and a `wrap_openai` call (tags, metadata), and a separate failing trace |
