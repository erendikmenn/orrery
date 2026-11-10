// A run in flight at its project's deletion, driven by the real RunTree:
// its patch names the project by name, and the run's first event fixes its
// project across the deletion (docs/contracts/langsmith-compat.md section 4.7).
import assert from "node:assert/strict";
import { test } from "node:test";

import { RunTree } from "langsmith";

import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

async function openRun(client, project) {
  const run = new RunTree({
    name: "in-flight",
    run_type: "chain",
    inputs: { question: "hi" },
    project_name: project,
    client,
  });
  await run.postRun();
  await client.awaitPendingTraceBatches();
  return run;
}

async function complete(client, run) {
  await run.end({ answer: 42 });
  await run.patchRun();
  await client.awaitPendingTraceBatches();
}

async function stored(id) {
  const response = await fetch(`${endpoint}/api/v1/runs/${id}`);
  assert.equal(response.status, 200);
  return response.json();
}

test("a late patch of a deleted project creates no project", { skip }, async () => {
  const client = makeClient();
  const project = uniqueProject("js-late-miss");
  const run = await openRun(client, project);
  const tombstone = (await client.readProject({ projectName: project })).id;
  await client.deleteProject({ projectName: project });

  await complete(client, run);
  assert.equal(await client.hasProject({ projectName: project }), false);
  const read = await stored(run.id);
  assert.equal(read.project_id, tombstone);
  assert.equal(read.status, "success");
});

test("a late patch leaves no fragment in a recreated project", { skip }, async () => {
  const client = makeClient();
  const project = uniqueProject("js-late-hit");
  const run = await openRun(client, project);
  const tombstone = (await client.readProject({ projectName: project })).id;
  await client.deleteProject({ projectName: project });

  // Live traffic brings the name back before the run ends.
  const newer = await openRun(client, project);
  const live = (await client.readProject({ projectName: project })).id;
  assert.notEqual(live, tombstone);

  await complete(client, run);
  const listed = [];
  for await (const row of client.listRuns({ projectName: project })) {
    listed.push(row.id);
  }
  assert.deepEqual(listed, [newer.id]);
  const read = await stored(run.id);
  assert.equal(read.project_id, tombstone);
  assert.equal(read.status, "success");
});
