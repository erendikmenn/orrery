// Number spellings of a JS producer (ADR 0024, ADR 0036): JSON.stringify
// writes 1e-7 and 1e+21, and orrery keeps those tokens in the stored payload
// and in usage_details, which both read surfaces return as sent.
import assert from "node:assert/strict";
import { test } from "node:test";

import { getCurrentRunTree, traceable } from "langsmith/traceable";

import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

test("JSON.stringify number spellings read back as sent", { skip }, async () => {
  assert.equal(JSON.stringify([1e-7, 1e21]), "[1e-7,1e+21]");
  const client = makeClient();
  const project = uniqueProject("js-numbers");
  let id;
  const llm = traceable(
    async () => {
      id = getCurrentRunTree().id;
      return {
        big: 1e21,
        small: 1e-7,
        usage_metadata: { input_tokens: 1, output_tokens: 1, input_cost: 1e-7 },
      };
    },
    {
      name: "numbers",
      run_type: "llm",
      client,
      project_name: project,
      tracingEnabled: true,
    },
  );
  await llm();
  await client.awaitPendingTraceBatches();

  const payload = await fetch(`${endpoint}/api/v1/runs/${id}/payloads/outputs`);
  assert.equal(payload.status, 200);
  const text = await payload.text();
  assert.ok(text.includes('"big":1e+21'), text);
  assert.ok(text.includes('"small":1e-7'), text);

  const detail = await fetch(`${endpoint}/api/v1/runs/${id}`);
  assert.equal(detail.status, 200);
  const body = await detail.text();
  assert.ok(
    body.includes('"usage_details":{"input_cost":1e-7,"input_tokens":1,"output_tokens":1}'),
    body,
  );
  const run = await client.readRun(id);
  assert.equal(run.prompt_cost, 1e-7);
});
