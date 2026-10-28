// LangSmith JS SDK tracing against orrery (docs/contracts/langsmith-compat.md
// section 12, tests 1 and 11 from JS): gzip-streamed multipart batches,
// end_time sent as epoch milliseconds, and a lone UTF-16 surrogate.
//
// Runs are read back with the SDK's own readRun (GET /runs/{id}) and
// listRuns (POST /runs/query), and through orrery's own API (/api/v1).
import assert from "node:assert/strict";
import { test } from "node:test";

import { getCurrentRunTree, traceable } from "langsmith/traceable";

import {
  endpoint,
  makeClient,
  recordMultipartRequests,
  skip,
  uniqueProject,
} from "./helpers.mjs";

/** GET /api/v1{path} of the orrery under test (local mode). */
async function api(path) {
  const response = await fetch(`${endpoint}/api/v1${path}`);
  assert.equal(response.status, 200, `GET ${path}`);
  return response.json();
}

const USAGE = { input_tokens: 7, output_tokens: 3, total_tokens: 10 };

test("nested runs stream as gzip multipart and read back", { skip }, async () => {
  const client = makeClient();
  const project = uniqueProject("js-nested");
  const recorder = recordMultipartRequests();
  const ids = {};
  const llm = traceable(
    async ({ prompt }) => {
      ids.llm = getCurrentRunTree().id;
      return { text: `echo ${prompt}`, usage_metadata: USAGE };
    },
    { name: "fake-llm", run_type: "llm" },
  );
  const pipeline = traceable(
    async ({ question }) => {
      ids.root = getCurrentRunTree().id;
      return (await llm({ prompt: question })).text;
    },
    { name: "pipeline", client, project_name: project, tracingEnabled: true },
  );
  try {
    assert.equal(await pipeline({ question: "hi" }), "echo hi");
    await client.awaitPendingTraceBatches();
  } finally {
    recorder.restore();
  }

  // /info enabled gzip: the batches were streamed (chunked) and gzipped,
  // and orrery accepted them.
  assert.ok(recorder.requests.length > 0);
  for (const request of recorder.requests) {
    assert.deepEqual(request, { encoding: "gzip", streamed: true, status: 202 });
  }
  assert.equal(client.multipartStreamingDisabled, false);

  const root = await client.readRun(ids.root);
  const child = await client.readRun(ids.llm);
  assert.equal(root.name, "pipeline");
  assert.equal(root.run_type, "chain");
  assert.equal(root.status, "success");
  assert.equal(root.trace_id, ids.root);
  assert.deepEqual(root.inputs, { question: "hi" });
  assert.equal(child.name, "fake-llm");
  assert.equal(child.run_type, "llm");
  assert.equal(child.status, "success");
  assert.equal(child.trace_id, ids.root);
  assert.equal(child.parent_run_id, ids.root);
  assert.ok(child.dotted_order.startsWith(`${root.dotted_order}.`));
  assert.equal(child.session_id, root.session_id);
  assert.deepEqual(
    [child.prompt_tokens, child.completion_tokens, child.total_tokens],
    [7, 3, 10],
  );
  // JS sends end_time as epoch milliseconds (and start_time as a string
  // with a microsecond counter): the end is stored, never before the
  // start by more than that millisecond.
  for (const run of [root, child]) {
    assert.ok(run.end_time, `${run.name} has an end time`);
    assert.ok(Date.parse(run.end_time) >= Date.parse(run.start_time) - 1);
  }

  // listRuns returns both, the child under its parent.
  const listed = [];
  for await (const run of client.listRuns({ projectName: project })) {
    listed.push(run);
  }
  assert.deepEqual(listed.map((run) => run.id).sort(), [ids.root, ids.llm].sort());
  const listedChild = listed.find((run) => run.id === ids.llm);
  assert.equal(listedChild.dotted_order, child.dotted_order);
  assert.equal(listedChild.total_tokens, 10);

  // orrery's own API: the run detail and the trace tree.
  const detail = await api(`/runs/${ids.llm}`);
  assert.equal(detail.name, "fake-llm");
  assert.deepEqual(detail.outputs.value.usage_metadata, USAGE);
  const tree = await api(`/traces/${ids.root}`);
  assert.deepEqual(
    tree.runs.map((run) => [run.id, run.depth]),
    [
      [ids.root, 0],
      [ids.llm, 1],
    ],
  );
});

test("a lone surrogate reads back as U+FFFD and streaming continues", { skip }, async () => {
  const client = makeClient();
  const project = uniqueProject("js-surrogate");
  const recorder = recordMultipartRequests();
  // What a string cut by UTF-16 index looks like.
  const cut = "😀".slice(0, 1);
  const ids = {};
  const withCut = traceable(
    async ({ text }) => {
      ids.cut = getCurrentRunTree().id;
      return { length: text.length };
    },
    {
      name: `cut${cut}`,
      client,
      project_name: project,
      tracingEnabled: true,
      metadata: { note: `${cut}meta` },
    },
  );
  const plain = traceable(
    async () => {
      ids.plain = getCurrentRunTree().id;
      return { ok: true };
    },
    { name: "plain", client, project_name: project, tracingEnabled: true },
  );
  try {
    await Promise.all([withCut({ text: `${cut}tail` }), plain()]);
    await client.awaitPendingTraceBatches();
  } finally {
    recorder.restore();
  }

  // No 422: the SDK keeps streaming.
  assert.ok(recorder.requests.length > 0);
  assert.ok(recorder.requests.every((request) => request.status === 202));
  assert.equal(client.multipartStreamingDisabled, false);

  const run = await client.readRun(ids.cut);
  assert.equal(run.name, "cut\uFFFD");
  assert.deepEqual(run.inputs, { text: "\uFFFDtail" });
  // In run metadata too.
  assert.equal(run.extra.metadata.note, "\uFFFDmeta");
  assert.equal(run.status, "success");
  const other = await client.readRun(ids.plain);
  assert.equal(other.name, "plain");
  assert.equal(other.status, "success");
  const detail = await api(`/runs/${ids.cut}`);
  assert.equal(detail.name, "cut\uFFFD");
  assert.deepEqual(detail.inputs.value, { text: "\uFFFDtail" });
  assert.equal(detail.metadata.note, "\uFFFDmeta");
  assert.equal(detail.extra.value.metadata.note, "\uFFFDmeta");
});

test("listRuns pages up to a limit over the page size", { skip }, async () => {
  const client = makeClient();
  const project = uniqueProject("js-big-limit");
  const traced = traceable(async ({ i }) => ({ i }), {
    name: "small",
    client,
    project_name: project,
    tracingEnabled: true,
  });
  for (let i = 0; i < 110; i += 1) {
    await traced({ i });
  }
  await client.awaitPendingTraceBatches();

  // listRuns sends its own limit as the page size and slices the pages
  // itself: a limit over orrery's page size of 100 is a full page.
  const listed = [];
  for await (const run of client.listRuns({ projectName: project, limit: 105 })) {
    listed.push(run.id);
  }
  assert.equal(new Set(listed).size, 105);
  const all = [];
  for await (const run of client.listRuns({ projectName: project, limit: 150 })) {
    all.push(run.id);
  }
  assert.equal(new Set(all).size, 110);
});
