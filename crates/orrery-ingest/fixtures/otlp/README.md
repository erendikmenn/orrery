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
`src/otlp/fixtures.rs` decode and normalize them. `vercel-ai.json` was captured
on 2026-11-06 the same way with its OTLP/JSON exporter unchanged, all exports of
the run joined into one request, and a local stand-in answering like an
OpenAI-compatible API instead of a provider. `pydantic-ai-2.0.0.json` was captured
on 2026-11-07 the same way, with all exports of the run joined into one request,
from the unchanged lab app against a local stand-in that scripts a tool call, a
refused `final_result` and a valid one. Its prompts, usage and answers are
synthetic, and it keeps the older producer covered now that the lab has moved on.

`claude-code.json` and `codex.json` are not whole captures. They hold spans
chosen from the native exports that the real-traffic campaign
([docs/testing/real-llm.md](../../../../docs/testing/real-llm.md)) recorded on
2026-11-06, converted from protobuf to OTLP/JSON as above, and edited so that no
personal or linking value remains (RL-010): the `user.*`, `organization.*`,
`session.id`, `gen_ai.conversation.id` and `anthropic.plan` attributes are
removed; request, response, client-request, tool-use, turn and conversation
ids are replaced with synthetic ones, each tool use keeping its pairing;
capture paths are cut to `/sandbox/run`; and the trace and span ids are
replaced with others derived from them, keeping each parent link. Everything
else, token counts and times included, is as exported. A Codex span whose
parent was not chosen points at that parent's derived id.

| File | Instrumentation (versions) | What the program did |
| --- | --- | --- |
| `gen-ai.json` | `opentelemetry-instrumentation-openai-v2` 2.4b0 with `opentelemetry-util-genai` 0.4b0, OpenTelemetry SDK 1.45.1, `OTEL_SEMCONV_STABILITY_OPT_IN=gen_ai_latest_experimental`, content capture `SPAN_ONLY` | an `invoke_agent` span (manual, with `gen_ai.conversation.id`) around an OpenAI chat call |
| `openinference.json` | `openinference-instrumentation-openai` 0.1.66 | an `AGENT` span with JSON `input.value`, a `TOOL` child, and an OpenAI chat call under `using_attributes` (session, user, metadata, tags) |
| `langfuse.json` | `langfuse` 5.0.4 (Python, OTel-based) with its OpenAI wrapper | `@observe` root, a `tool` observation and a generation, under `propagate_attributes` (session, user, tags, metadata) |
| `traceloop.json` | `traceloop-sdk` 0.62.4 with `opentelemetry-instrumentation-openai` 0.62.4 | a `@workflow` calling a `@task` that makes an OpenAI chat call, with association properties |
| `traceloop-ollama.json` | `traceloop-sdk` 0.62.4 with `opentelemetry-instrumentation-ollama` 0.62.4, `ollama` 0.6.3 | a `@workflow` making an Ollama chat call: the indexed `gen_ai.prompt.N.*` / `gen_ai.completion.N.*` form, `llm.request.type` and `llm.usage.total_tokens` |
| `langsmith.json` | `langsmith` 0.14.13 in OTel mode (`LANGSMITH_TRACING_MODE=otel`, the SDK's own tracer provider), sent to `/langsmith/otel/v1/traces` | `@traceable` pipeline with a tool and a `wrap_openai` call (tags, metadata), and a separate failing trace |
| `vercel-ai.json` | `ai` 6.0.319 with `@ai-sdk/openai-compatible` 2.0.88, `experimental_telemetry` (inputs and outputs recorded, a `functionId` and metadata), OpenTelemetry JS SDK 2.12.0 | `generateText`, `streamText`, `generateText` with a tool and two steps, and `embed` |
| `pydantic-ai-2.0.0.json` | `pydantic-ai-slim` 2.0.0 with `genai-prices` 0.0.62, `InstrumentationSettings` native telemetry, OpenTelemetry SDK 1.45.1 | an agent with a tool and a typed output: tool call, a validation retry, then the answer |
| `claude-code-synthetic.json` | none: a synthetic export in the shape of Claude Code's native OTel export, hand-written with `@example.invalid` identity values, not captured | two spans carrying `user.email`, `user.id`, `user.account_id`, `user.account_uuid`, `organization.id` and `session.id` |
| `claude-code.json` | Claude Code 2.1.291 (macOS) and 2.1.319 (Linux) native OTel export, scope `com.anthropic.claude_code.tracing` | two interactions with three model calls (`claude_code.llm_request`, one with a cache read of 0) and two tools, one failing |
| `codex.json` | Codex 0.166.0-alpha.6 and 0.167.0 native OTel export (`codex_exec`) | one turn down to its usage span and a sibling stream handler, and two more usage spans: one of 0.167.0, one with reasoning tokens |
