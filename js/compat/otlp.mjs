// The compat OTLP cell for OpenTelemetry JS: one exporter against orrery.
//
//   node otlp.mjs --endpoint http://127.0.0.1:<port> --grpc http://127.0.0.1:<port> \
//     --exporter http-proto|http-json|grpc --out result.json
//
// The same GenAI span tree as python/compat/otlp_suite.py; read back through /api/v1.
import { randomUUID } from "node:crypto";
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { BasicTracerProvider, SimpleSpanProcessor } from "@opentelemetry/sdk-trace-base";
import { context, trace } from "@opentelemetry/api";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, value, index, all) => {
    if (value.startsWith("--")) pairs.push([value.slice(2), all[index + 1]]);
    return pairs;
  }, []),
);
const endpoint = args.endpoint.replace(/\/$/, "");
const require = createRequire(import.meta.url);
const version = require("@opentelemetry/sdk-trace-base/package.json").version;
const project = `compat-otlp-js-${args.exporter}-${randomUUID().slice(0, 8)}`;
const result = { sdk: "opentelemetry-js", version, exporter: args.exporter, node: process.version };

async function api(method, path, body) {
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method, headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status}`);
  return response.json();
}

async function exporter() {
  if (args.exporter === "http-proto") {
    const { OTLPTraceExporter } = await import("@opentelemetry/exporter-trace-otlp-proto");
    return new OTLPTraceExporter({ url: `${endpoint}/v1/traces`, headers: { "Langsmith-Project": project } });
  }
  if (args.exporter === "http-json") {
    const { OTLPTraceExporter } = await import("@opentelemetry/exporter-trace-otlp-http");
    return new OTLPTraceExporter({ url: `${endpoint}/v1/traces`, headers: { "Langsmith-Project": project } });
  }
  const { OTLPTraceExporter } = await import("@opentelemetry/exporter-trace-otlp-grpc");
  const { Metadata } = await import("@grpc/grpc-js");
  const metadata = new Metadata();
  metadata.set("langsmith-project", project);
  return new OTLPTraceExporter({ url: args.grpc, metadata });
}

try {
  const processor = new SimpleSpanProcessor(await exporter());
  const provider = typeof BasicTracerProvider.prototype.addSpanProcessor === "function"
    ? new BasicTracerProvider()
    : new BasicTracerProvider({ spanProcessors: [processor] });
  if (typeof provider.addSpanProcessor === "function") provider.addSpanProcessor(processor);
  const tracer = provider.getTracer("orrery.compat");
  const root = tracer.startSpan("invoke_agent compat", { attributes: { "gen_ai.operation.name": "invoke_agent" } });
  const child = tracer.startSpan("chat gpt-compat", {
    attributes: {
      "gen_ai.operation.name": "chat", "gen_ai.system": "openai",
      "gen_ai.request.model": "gpt-compat", "gen_ai.usage.input_tokens": 13,
      "gen_ai.usage.output_tokens": 5, "gen_ai.prompt.0.role": "user",
      "gen_ai.prompt.0.content": "hello", "gen_ai.completion.0.role": "assistant",
      "gen_ai.completion.0.content": "hi",
    },
  }, trace.setSpan(context.active(), root));
  child.end();
  root.end();
  await provider.forceFlush();
  await provider.shutdown();
  const deadline = Date.now() + 30000;
  let runs = [];
  while (Date.now() < deadline && runs.length < 2) {
    const projects = (await api("GET", "/projects")).items.filter((p) => p.name === project);
    if (projects.length) {
      runs = (await api("POST", "/runs/query", {
        project_ids: [projects[0].id], limit: 10,
        time_range: { from: "2000-01-01T00:00:00Z", to: "2100-01-01T00:00:00Z" },
      })).items;
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  if (runs.length !== 2) throw new Error(`${runs.length} runs in ${project}`);
  const byName = Object.fromEntries(runs.map((r) => [r.name, r]));
  const chat = await api("GET", `/runs/${byName["chat gpt-compat"].id}`);
  if (chat.run_type !== "llm") throw new Error(`run_type ${chat.run_type}`);
  if (chat.parent_run_id !== byName["invoke_agent compat"].id) throw new Error("parent link");
  if (chat.prompt_tokens !== 13 || chat.completion_tokens !== 5) throw new Error("usage");
  result.status = "passed";
} catch (error) {
  result.status = "failed";
  result.error = String(error?.stack ?? error).slice(0, 600);
}
writeFileSync(args.out, JSON.stringify(result, null, 2));
process.exit(result.status === "passed" ? 0 : 1);
