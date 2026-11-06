import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import net from 'node:net';
import { assertAttributes } from './assertions.mjs';
import { generateText, streamText } from 'ai';
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { NodeTracerProvider } from '@opentelemetry/sdk-trace-node';
import { SimpleSpanProcessor, InMemorySpanExporter } from '@opentelemetry/sdk-trace-node';
import { OTLPTraceExporter } from '@opentelemetry/exporter-trace-otlp-http';

const endpoint = process.env.ORRERY_E2E_ENDPOINT;
const fixture = ['shipped', 'pending', 'delivered'][Number(process.env.ORRERY_LAB_CASE ?? 0) % 3];
const project = 'lab-vercel-' + randomUUID();
const attempts = [];
const connect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function (...args) {
  const options = Array.isArray(args[0]) ? args[0][0] : args[0];
  const host = typeof options === 'object' ? options?.host : typeof args[1] === 'string' ? args[1] : undefined;
  if (host && !['localhost', '127.0.0.1', '::1'].includes(host)) {
    attempts.push(host);
    throw new Error('lab denied external application egress');
  }
  return connect.apply(this, args);
};
const memory = new InMemorySpanExporter();
const provider = new NodeTracerProvider({ spanProcessors: [
  new SimpleSpanProcessor(new OTLPTraceExporter({ url: endpoint + '/v1/traces', headers: { 'Langsmith-Project': project } })),
  new SimpleSpanProcessor(memory),
] });
provider.register();
const openai = createOpenAICompatible({ name: 'lab', baseURL: process.env.ORRERY_LAB_GATEWAY, apiKey: 'lab-local-only' });
const options = { model: openai(process.env.ORRERY_LAB_MODEL), maxOutputTokens: 128, maxRetries: 0, experimental_telemetry: { isEnabled: true, recordInputs: true, recordOutputs: true, tracer: provider.getTracer('lab-vercel') } };
const plain = await generateText({ ...options, prompt: `Copy this status label exactly, with no explanation: ${fixture}` });
const stream = streamText({ ...options, prompt: `Copy this status label exactly, with no explanation: ${fixture}` });
let answer = '';
for await (const chunk of stream.textStream) answer += chunk;
assert.ok(plain.text.toLowerCase().includes(fixture) && answer.toLowerCase().includes(fixture), JSON.stringify({ expected: fixture, plain: plain.text, streamed: answer }));
const streamedUsage = await stream.usage;
assert.ok(plain.usage.totalTokens > 0 && streamedUsage.totalTokens > 0);
await provider.forceFlush();
const spans = memory.getFinishedSpans();
assert.ok(spans.length >= 4);
const uuid = hex => `${hex.slice(0,8)}-${hex.slice(8,12)}-${hex.slice(12,16)}-${hex.slice(16,20)}-${hex.slice(20)}`;
const id = context => uuid(context.spanId + context.traceId.slice(16));
const runs = [];
for (const span of spans) {
  const response = await fetch(`${endpoint}/api/v1/runs/${id(span.spanContext())}`);
  assert.equal(response.status, 200);
  const run = await response.json();
  assert.equal(run.name, span.name);
  assert.equal(run.parent_run_id, span.parentSpanContext ? id(span.parentSpanContext) : null);
  assertAttributes(run.attributes.span, span.attributes);
  if (/\.do(Generate|Stream)$/.test(span.name)) {
    assert.equal(run.run_type, 'llm', span.name);
    assert.equal(run.prompt_tokens, span.attributes['gen_ai.usage.input_tokens'], span.name);
    assert.equal(run.completion_tokens, span.attributes['gen_ai.usage.output_tokens'], span.name);
    assert.ok(run.inputs.value.messages.length > 0 && run.outputs.value.output, span.name);
  }
  runs.push({ id: run.id, parent_run_id: run.parent_run_id, run_type: run.run_type, error: !!run.error });
}
assert.equal(attempts.length, 0);
await provider.shutdown();
writeFileSync(process.env.ORRERY_LAB_RESULT, JSON.stringify({ app: 'vercel', project, case: fixture, answer, runs, egress_attempts: attempts, usage: [plain.usage, streamedUsage], mapping: 'Native ai.* attributes are preserved and normalized by the OTLP mapping rules.' }));
