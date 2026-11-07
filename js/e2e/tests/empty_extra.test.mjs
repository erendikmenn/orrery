// A patch's `extra` through the JS SDK's own paths, with no model call.
//
// Unlike Python, the client stamps every `extra` it sends, `{}` included, so
// no patch reaches orrery empty. The last test pins what no server rule can
// repair: docs/contracts/langsmith-compat.md section 4.2.
import assert from "node:assert/strict";
import { test } from "node:test";

import { Client } from "langsmith";
import { RunTree } from "langsmith/run_trees";

import { endpoint, skip, uniqueProject } from "./helpers.mjs";

const REVISION = "rl-012-revision";
// Each test file runs in its own process, and clean-env.mjs ran before this.
process.env.LANGSMITH_REVISION_ID = REVISION;

function client(options = {}) {
  return new Client({
    apiUrl: `${endpoint}/langsmith`,
    apiKey: undefined,
    ...options,
  });
}

function tree(sdk, prefix, extra) {
  return new RunTree({
    name: "root",
    inputs: { q: "hi" },
    client: sdk,
    project_name: uniqueProject(prefix),
    tracingEnabled: true,
    extra,
  });
}

/** GET /api/v1/runs/{id} of the orrery under test (local mode). */
async function nativeRun(id) {
  const response = await fetch(`${endpoint}/api/v1/runs/${id}`);
  assert.equal(response.status, 200);
  return response.json();
}

test(
  "a RunTree's post and patch keep the stamped extra",
  { skip },
  async () => {
    const sdk = client();
    const run = tree(sdk, "js-empty-extra");
    await run.postRun();
    await sdk.awaitPendingTraceBatches();
    await run.end({ answer: 1 });
    await run.patchRun();
    await sdk.awaitPendingTraceBatches();
    const stored = await sdk.readRun(run.id);
    assert.deepEqual(stored.outputs, { answer: 1 });
    assert.equal(stored.extra.metadata.revision_id, REVISION);
    assert.equal(stored.extra.runtime.sdk, "langsmith-js");
  },
);

test(
  "an unbatched PATCH with an empty extra stores the stamp",
  { skip },
  async () => {
    const sdk = client({ autoBatchTracing: false });
    const run = tree(sdk, "js-empty-extra-patch", {
      metadata: { caller: "yes" },
    });
    await run.postRun();
    await sdk.updateRun(run.id, {
      extra: {},
      outputs: { answer: 1 },
      end_time: Date.now(),
    });
    const stored = await sdk.readRun(run.id);
    assert.deepEqual(stored.outputs, { answer: 1 });
    assert.equal(stored.extra.metadata.revision_id, REVISION);
    assert.equal(stored.extra.runtime.sdk, "langsmith-js");
    assert.equal(stored.extra.metadata.caller, undefined);
  },
);

test(
  "limit: a batched updateRun replaces the caller's keys with the stamp",
  { skip },
  async () => {
    const sdk = client();
    const run = tree(sdk, "js-empty-extra-limit", {
      metadata: { caller: "yes", thread_id: "t-js" },
    });
    await run.postRun();
    await sdk.awaitPendingTraceBatches();
    assert.equal((await nativeRun(run.id)).metadata.caller, "yes");
    await sdk.updateRun(run.id, {
      trace_id: run.trace_id,
      dotted_order: run.dotted_order,
      outputs: { answer: 1 },
      end_time: Date.now(),
    });
    await sdk.awaitPendingTraceBatches();
    const stored = await sdk.readRun(run.id);
    assert.deepEqual(stored.outputs, { answer: 1 });
    assert.equal(stored.extra.metadata.caller, undefined);
    assert.equal(stored.extra.metadata.revision_id, REVISION);
    // Nulls never overwrite: what the stamp lacks keeps its value.
    const native = await nativeRun(run.id);
    assert.equal(native.thread_id, "t-js");
    assert.equal(native.metadata.caller, undefined);
  },
);
