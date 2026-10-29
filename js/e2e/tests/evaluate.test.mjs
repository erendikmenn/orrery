// Experiments through the langsmith JS SDK's evaluate()
// (docs/contracts/langsmith-compat.md section 8, contract test 6): a
// target that calls OpenRouter, a code evaluator, an LLM judge calling
// OpenRouter and a summary evaluator over a small dataset with two
// repetitions; read back through the SDK (the experiment project and its
// final PATCH, root runs referencing the examples, feedback pointing at
// runs of the `evaluators` project, the summary score) and through
// orrery's /api/v1/experiments and /api/v1/experiments/compare.
//
// Skips without OPENROUTER_API_KEY; each call is a few tokens. The key is
// read from the environment and never printed.
import assert from "node:assert/strict";
import { test } from "node:test";

import { evaluate } from "langsmith/evaluation";
import { traceable } from "langsmith/traceable";

import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

const OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1";
const model = process.env.ORRERY_TEST_MODEL || "anthropic/claude-haiku-5.5";
const QUESTIONS = [
  ["What is 2+2? Reply with the number only.", "4"],
  ["What is 3+3? Reply with the number only.", "6"],
];
const REPETITIONS = 2;

async function collect(iterable) {
  const items = [];
  for await (const item of iterable) {
    items.push(item);
  }
  return items;
}

async function api(path, body) {
  const init = body
    ? {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }
    : {};
  const response = await fetch(`${endpoint}/api/v1${path}`, init);
  assert.equal(response.status, 200, path);
  return response.json();
}

// One chat completion, traced as an LLM run with its token usage.
const chat = traceable(
  async (content, maxTokens) => {
    const response = await fetch(`${OPENROUTER_BASE_URL}/chat/completions`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${process.env.OPENROUTER_API_KEY}`,
      },
      body: JSON.stringify({
        model,
        messages: [{ role: "user", content }],
        max_tokens: maxTokens,
        temperature: 0,
      }),
    });
    assert.equal(response.status, 200, "OpenRouter answered");
    const completion = await response.json();
    const usage = completion.usage ?? {};
    return {
      content: (completion.choices?.[0]?.message?.content ?? "").trim(),
      usage_metadata: {
        input_tokens: usage.prompt_tokens ?? 0,
        output_tokens: usage.completion_tokens ?? 0,
        total_tokens: usage.total_tokens ?? 0,
      },
    };
  },
  { name: "openrouter", run_type: "llm" },
);

const skipped = skip || (process.env.OPENROUTER_API_KEY ? false : "OPENROUTER_API_KEY is not set");

test("evaluate() runs an experiment through OpenRouter", { skip: skipped }, async () => {
  const client = makeClient();
  const dataset = await client.createDataset(uniqueProject("js-evaluate"));
  await client.createExamples(
    QUESTIONS.map(([question, answer]) => ({
      dataset_id: dataset.id,
      inputs: { question },
      outputs: { answer },
    })),
  );

  const target = async (inputs) => ({ answer: (await chat(inputs.question, 5)).content });
  const exact = ({ outputs, referenceOutputs }) => ({
    key: "exact",
    score: String(outputs.answer).startsWith(referenceOutputs.answer),
  });
  const judge = async ({ inputs, outputs, referenceOutputs }) => {
    const prompt =
      `Question: ${inputs.question}\nReference answer: ${referenceOutputs.answer}\n` +
      `Given answer: ${outputs.answer}\nIs the given answer correct? Reply yes or no.`;
    const verdict = (await chat(prompt, 2)).content.toLowerCase();
    return { key: "judge", score: verdict.startsWith("y") };
  };
  const accuracy = ({ outputs, referenceOutputs }) => ({
    key: "accuracy",
    score:
      outputs.filter((o, i) => String(o.answer).startsWith(referenceOutputs[i].answer)).length /
      outputs.length,
  });

  const results = await evaluate(target, {
    data: dataset.name,
    evaluators: [exact, judge],
    summaryEvaluators: [accuracy],
    experimentPrefix: "e2e-js-evaluate",
    numRepetitions: REPETITIONS,
    maxConcurrency: 2,
    client,
  });
  await client.awaitPendingTraceBatches();
  assert.equal(results.results.length, QUESTIONS.length * REPETITIONS);

  // The experiment and its final PATCH (no end_time; the progress hints
  // and the end mark kept in extra.__progress).
  const project = await client.readProject({ projectName: results.experimentName });
  assert.equal(project.reference_dataset_id, dataset.id);
  assert.ok(project.extra.metadata.dataset_version);
  assert.equal(project.extra.__progress.num_repetitions, REPETITIONS);
  assert.ok(project.extra.__progress.ended_at);

  // Root runs reference the examples, twice each.
  const examples = await collect(client.listExamples({ datasetId: dataset.id }));
  const roots = await collect(client.listRuns({ projectId: project.id, isRoot: true }));
  assert.equal(roots.length, QUESTIONS.length * REPETITIONS);
  const perExample = {};
  for (const run of roots) {
    perExample[run.reference_example_id] = (perExample[run.reference_example_id] ?? 0) + 1;
  }
  assert.deepEqual(Object.fromEntries(examples.map((e) => [e.id, REPETITIONS])), perExample);

  // Feedback on every root, the judge's pointing at its run in the
  // evaluators project.
  const evaluators = await client.readProject({ projectName: "evaluators" });
  const feedback = await collect(client.listFeedback({ runIds: roots.map((r) => r.id) }));
  const byKey = {};
  for (const entry of feedback) {
    byKey[entry.key] = (byKey[entry.key] ?? 0) + 1;
  }
  assert.equal(byKey.exact, roots.length);
  assert.equal(byKey.judge, roots.length);
  for (const entry of feedback.filter((f) => f.key === "judge")) {
    const source = entry.feedback_source.metadata.__run.run_id;
    const evaluatorRun = await client.readRun(source);
    assert.equal(evaluatorRun.session_id, evaluators.id);
  }
  const withStats = await client.readProject({ projectId: project.id, includeStats: true });
  assert.ok("accuracy" in withStats.session_feedback_stats);

  // orrery's API: the experiment and a comparison with its repetitions.
  const page = await api(`/experiments?dataset_id=${dataset.id}`);
  assert.equal(page.items.length, 1);
  const [experiment] = page.items;
  assert.equal(experiment.id, project.id);
  assert.equal(experiment.status, "finished");
  assert.equal(experiment.repetitions, REPETITIONS);
  assert.equal(experiment.aggregates.run_count, roots.length);
  assert.ok(experiment.aggregates.total_tokens > 0);
  assert.equal(experiment.aggregates.feedback_stats.exact.n, roots.length);
  assert.ok("accuracy" in experiment.aggregates.summary_feedback_stats);
  const compared = await api("/experiments/compare", { experiment_ids: [project.id] });
  assert.equal(compared.rows.length, QUESTIONS.length);
  for (const row of compared.rows) {
    const runs = row.results[project.id];
    assert.equal(runs.length, REPETITIONS);
    for (const run of runs) {
      assert.equal(run.status, "success");
      assert.ok(run.total_tokens > 0);
      assert.ok(run.feedback.judge[0].source_run_id);
    }
  }
});
