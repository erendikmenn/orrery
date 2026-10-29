import assert from "node:assert/strict";
import { test } from "node:test";
import { Client } from "langsmith";
import { evaluate } from "langsmith/evaluation";
import { uniqueProject } from "./helpers.mjs";

const endpoint = process.env.ORRERY_E2E_AUTH_ENDPOINT;
const skip = !(endpoint && process.env.ORRERY_E2E_API_KEY);

test(
  "evaluate includes authenticated attachments for each repetition",
  { skip },
  async () => {
    const client = new Client({
      apiUrl: `${endpoint}/langsmith`,
      apiKey: process.env.ORRERY_E2E_API_KEY,
    });
    const dataset = await client.createDataset(
      uniqueProject("js-evaluate-attachments"),
    );
    const bytes = Uint8Array.from(
      { length: 70_000 },
      (_, i) => (i * 31 + 7) % 256,
    );
    let experimentName;
    try {
      const [example] = await client.createExamples([
        {
          dataset_id: dataset.id,
          inputs: { question: "size" },
          attachments: { note: ["application/octet-stream", bytes] },
        },
      ]);
      const target = async (inputs, { attachments }) => {
        assert.deepEqual(inputs, { question: "size" });
        const response = await fetch(attachments.note.presigned_url);
        assert.equal(response.status, 200);
        const received = new Uint8Array(await response.arrayBuffer());
        assert.deepEqual(received, bytes);
        return { byte_count: received.length };
      };
      const result = await evaluate(target, {
        data: dataset.name,
        client,
        includeAttachments: true,
        numRepetitions: 2,
        maxConcurrency: 2,
        experimentPrefix: "js-authenticated-attachments",
      });
      experimentName = result.experimentName;
      assert.equal(result.results.length, 2);
      assert.ok(result.results.every((row) => !row.run.error));
      await client.awaitPendingTraceBatches();
      const runs = [];
      for await (const run of client.listRuns({
        projectName: experimentName,
        isRoot: true,
      }))
        runs.push(run);
      assert.equal(runs.length, 2);
      for (const run of runs) {
        assert.equal(run.reference_example_id, example.id);
        assert.deepEqual(run.outputs, { byte_count: bytes.length });
      }
    } finally {
      if (experimentName)
        await client.deleteProject({ projectName: experimentName });
      await client.deleteDataset({ datasetId: dataset.id });
    }
  },
);
