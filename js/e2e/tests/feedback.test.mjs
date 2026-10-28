// Feedback through the langsmith JS SDK (docs/contracts/langsmith-compat.md
// section 6): createFeedback batched (runId and traceId: a feedback part of
// /runs/multipart) and direct (POST /feedback), readFeedback, listFeedback,
// updateFeedback, deleteFeedback, project-level feedback, and a feedback
// filter through listRuns.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { test } from "node:test";

import { getCurrentRunTree, traceable } from "langsmith/traceable";

import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

async function collect(iterable) {
  const items = [];
  for await (const item of iterable) {
    items.push(item);
  }
  return items;
}

test("feedback is created, read, listed, updated and deleted", { skip }, async () => {
  const client = makeClient();
  const projectName = uniqueProject("js-feedback");
  let runId;
  const answer = traceable(
    async ({ question }) => {
      runId = getCurrentRunTree().id;
      return question.includes("2+2") ? "4" : "?";
    },
    { name: "answer", client, project_name: projectName, tracingEnabled: true },
  );
  await answer({ question: "2+2?" });
  await client.awaitPendingTraceBatches();
  const project = await client.readProject({ projectName });
  const run = await client.readRun(runId);

  // Batched: runId and traceId make it a feedback part of /runs/multipart.
  const batched = randomUUID();
  await client.createFeedback(runId, "correctness", {
    score: 0.75,
    comment: "close",
    feedbackId: batched,
    traceId: runId,
    sessionId: project.id,
    startTime: run.start_time,
  });
  // Direct: without traceId it is POST /feedback.
  const direct = randomUUID();
  await client.createFeedback(runId, "helpfulness", {
    score: true,
    value: "yes",
    feedbackId: direct,
    sessionId: project.id,
  });
  await client.awaitPendingTraceBatches();

  const first = await client.readFeedback(batched);
  assert.equal(first.key, "correctness");
  assert.equal(first.score, 0.75);
  assert.equal(first.run_id, runId);
  assert.equal(first.trace_id, runId);
  assert.equal(first.session_id, project.id);
  const second = await client.readFeedback(direct);
  assert.equal(second.score, true);
  assert.equal(second.value, "yes");

  const listed = await collect(client.listFeedback({ runIds: [runId] }));
  assert.deepEqual(new Set(listed.map((f) => f.id)), new Set([batched, direct]));
  const byKey = await collect(
    client.listFeedback({ runIds: [runId], feedbackKeys: ["helpfulness"] }),
  );
  assert.deepEqual(
    byKey.map((f) => f.id),
    [direct],
  );

  await client.updateFeedback(batched, { score: 0.5, comment: "revised" });
  const updated = await client.readFeedback(batched);
  assert.equal(updated.score, 0.5);
  assert.equal(updated.comment, "revised");
  assert.equal(updated.key, "correctness");

  const filtered = await collect(
    client.listRuns({
      projectName,
      filter: 'and(eq(feedback_key, "correctness"), gte(feedback_score, 0.5))',
    }),
  );
  assert.deepEqual(
    filtered.map((r) => r.id),
    [runId],
  );
  assert.equal(filtered[0].feedback_stats.correctness.n, 1);

  // Project-level feedback (summary scores): no run.
  const summary = await client.createFeedback(null, "f1", {
    score: 0.9,
    projectId: project.id,
  });
  const read = await client.readFeedback(summary.id);
  assert.equal(read.run_id, null);
  assert.equal(read.session_id, project.id);

  await client.deleteFeedback(direct);
  await assert.rejects(client.readFeedback(direct), /404|not found/i);
  const remaining = await collect(client.listFeedback({ runIds: [runId] }));
  assert.deepEqual(
    remaining.map((f) => f.id),
    [batched],
  );

  const stored = await (await fetch(`${endpoint}/api/v1/feedback?run_id=${runId}`)).json();
  assert.deepEqual(
    stored.items.map((f) => f.id),
    [batched],
  );
  await client.deleteProject({ projectId: project.id });
});
