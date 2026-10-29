import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { test } from "node:test";
import { Client } from "langsmith";
import { uniqueProject } from "./helpers.mjs";

const endpoint = process.env.ORRERY_E2E_AUTH_ENDPOINT;
const skip = !(endpoint && process.env.ORRERY_E2E_API_KEY);
async function collect(iterable) {
  const items = [];
  for await (const item of iterable) items.push(item);
  return items;
}
async function native(path, body) {
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "x-api-key": process.env.ORRERY_E2E_API_KEY,
    },
    body: JSON.stringify(body),
  });
  assert.equal(response.status, 200);
  return response.json();
}

test(
  "annotation queues and feedback configurations through the JS SDK",
  { skip },
  async () => {
    const client = new Client({
      apiUrl: `${endpoint}/langsmith`,
      apiKey: process.env.ORRERY_E2E_API_KEY,
    });
    const project = await client.createProject({
      projectName: uniqueProject("js-review"),
    });
    const runId = randomUUID();
    const key = `review-${randomUUID()}`;
    let queue;
    try {
      await client.createRun({
        id: runId,
        name: "review-target",
        run_type: "chain",
        project_name: project.name,
        inputs: { question: "yes" },
        outputs: { answer: "YES" },
        start_time: Date.now(),
        end_time: Date.now(),
      });
      await client.awaitPendingTraceBatches();
      const run = await client.readRun(runId);
      const feedbackConfig = { type: "continuous", min: 0, max: 1 };
      const config = await client.createFeedbackConfig({
        feedbackKey: key,
        feedbackConfig,
      });
      assert.equal(config.is_enforced, true);
      assert.deepEqual(
        await client.createFeedbackConfig({ feedbackKey: key, feedbackConfig }),
        config,
      );
      await assert.rejects(
        client.createFeedbackConfig({
          feedbackKey: key,
          feedbackConfig: { type: "continuous", min: 0, max: 2 },
        }),
        /400|different feedback config/i,
      );
      assert.equal(
        (await client.updateFeedbackConfig(key, { isLowerScoreBetter: true }))
          .is_lower_score_better,
        true,
      );
      assert.deepEqual(
        (
          await collect(client.listFeedbackConfigs({ feedbackKeys: [key] }))
        ).map((c) => c.feedback_key),
        [key],
      );
      queue = await client.createAnnotationQueue({
        name: uniqueProject("js-queue"),
        rubricInstructions: "Check correctness",
        rubricItems: [
          {
            feedback_key: key,
            description: "One for correct",
            is_required: true,
          },
        ],
      });
      await assert.rejects(client.deleteFeedbackConfig(key), /409|conflict/i);
      assert.equal(
        (await client.readAnnotationQueue(queue.id)).rubric_instructions,
        "Check correctness",
      );
      assert.deepEqual(
        (
          await collect(client.listAnnotationQueues({ queueIds: [queue.id] }))
        ).map((q) => q.id),
        [queue.id],
      );
      await client.updateAnnotationQueue(queue.id, { description: "updated" });
      assert.equal(
        (await client.readAnnotationQueue(queue.id)).description,
        "updated",
      );
      await client.addRunsToAnnotationQueue(queue.id, [runId]);
      await client.addRunsToAnnotationQueue(queue.id, [
        { runId, sessionId: project.id, startTime: run.start_time },
      ]);
      assert.deepEqual(
        (await collect(client.listRunsFromAnnotationQueue(queue.id))).map(
          (r) => r.id,
        ),
        [runId],
      );
      assert.equal(
        (await client.getRunFromAnnotationQueue(queue.id, 0)).id,
        runId,
      );
      assert.deepEqual(await client.getSizeFromAnnotationQueue(queue.id), {
        size: 1,
      });
      const base = `/annotation-queues/${queue.id}/items`;
      const item = await native(`${base}/next`, { reviewer: "JS reviewer" });
      const review = await native(`${base}/${item.id}/submit`, {
        status: "completed",
        reviewer: "JS reviewer",
        scores: [{ key, score: 1 }],
      });
      const feedback = await client.readFeedback(review.feedback[0].id);
      assert.equal(feedback.feedback_source.user_name, "JS reviewer");
      assert.equal(feedback.feedback_source.metadata.queue_id, queue.id);
      assert.deepEqual(
        (
          await collect(
            client.listRunsFromAnnotationQueue(queue.id, {
              status: "completed",
            }),
          )
        ).map((r) => r.id),
        [runId],
      );
      const camelKey = `${key}-camel`;
      await client.createFeedback(runId, camelKey, {
        score: 1,
        feedbackConfig,
      });
      await assert.rejects(
        client.createFeedback(runId, camelKey, { score: 2 }),
        /422|range/i,
      );
      await client.deleteFeedbackConfig(camelKey);
      await client.deleteRunFromAnnotationQueue(queue.id, item.id);
      assert.deepEqual(
        await collect(client.listRunsFromAnnotationQueue(queue.id)),
        [],
      );
    } finally {
      if (queue) await client.deleteAnnotationQueue(queue.id);
      await client.deleteFeedbackConfig(key);
      await client.deleteProject({ projectId: project.id });
    }
  },
);
