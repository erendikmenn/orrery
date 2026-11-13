// The compat core suite for the LangSmith JS SDK (RB 6.2), run in one matrix
// cell's own install of `langsmith` by `python -m tools.compat`, never by js/e2e:
//
//   node core.mjs --endpoint http://127.0.0.1:<port> --out result.json
//
// Writes through the cell's SDK, reads back through orrery's own /api/v1. A check
// the version cannot express is `unsupported` with the missing name.
import { randomUUID } from "node:crypto";
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { Client } from "langsmith";
import { traceable } from "langsmith/traceable";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, value, index, all) => {
    if (value.startsWith("--")) pairs.push([value.slice(2), all[index + 1]]);
    return pairs;
  }, []),
);
const endpoint = args.endpoint.replace(/\/$/, "");
// The JS SDK traces only when tracing is switched on in its environment.
process.env.LANGSMITH_TRACING = "true";
const version = createRequire(import.meta.url)("langsmith/package.json").version;
const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
const results = {};

class Unsupported extends Error {}

async function api(method, path, body) {
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status}`);
  const text = await response.text();
  return text ? JSON.parse(text) : null;
}

async function wait(what, probe, timeout = 30000) {
  const deadline = Date.now() + timeout;
  let last;
  while (Date.now() < deadline) {
    try {
      const value = await probe();
      if (value) return value;
    } catch (error) {
      last = error;
    }
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  throw new Error(`${what} not visible: ${last}`);
}

function assert(condition, message) {
  if (!condition) throw new Error(`assertion failed: ${message}`);
}

const value = (detail, field) => detail[field]?.value ?? detail[field];
const project = (name) => `compat-js-${name}-${randomUUID().slice(0, 8)}`;
// Runs of a project, found by name: traceable's run id option is not in every version.
async function runsOf(projectName, count) {
  return wait(`${count} runs of ${projectName}`, async () => {
    const found = (await api("GET", "/projects")).items.filter((p) => p.name === projectName);
    if (!found.length) return null;
    const page = await api("POST", "/runs/query", {
      project_ids: [found[0].id], limit: 50,
      time_range: { from: "2000-01-01T00:00:00Z", to: "2100-01-01T00:00:00Z" },
    });
    return page.items.length >= count && page.items;
  });
}
const flush = async () => {
  if (typeof client.awaitPendingTraceBatches === "function") {
    await client.awaitPendingTraceBatches();
  }
};

const checks = {
  "j01-traceable-tree-with-usage": async () => {
    const projectName = project("j01");
    const model = traceable(
      async (prompt) => ({
        choices: [{ message: { role: "assistant", content: prompt.toUpperCase() } }],
        usage_metadata: { input_tokens: 11, output_tokens: 7, total_tokens: 18 },
      }),
      { name: "model", run_type: "llm", client, project_name: projectName },
    );
    const agent = traceable(
      async (question) => (await model(question)).choices[0].message.content,
      { name: "agent", run_type: "chain", client, project_name: projectName },
    );
    assert((await agent("hello")) === "HELLO", "agent output");
    await flush();
    const id = (await runsOf(projectName, 2)).find((r) => r.name === "agent").id;
    const detail = await api("GET", `/runs/${id}`);
    assert(detail.name === "agent" && detail.status === "success", JSON.stringify(detail.status));
    const tree = await wait("the child", async () =>
      (await api("GET", `/traces/${id}`)).runs.filter((r) => r.name === "model"),
    );
    const child = await api("GET", `/runs/${tree[0].id}`);
    assert(child.parent_run_id === id, "parent link");
    assert(child.prompt_tokens === 11 && child.completion_tokens === 7, "usage");
  },
  "j03-manual-create-update": async () => {
    const id = randomUUID();
    const projectName = project("j03");
    await client.createRun({
      id, name: "manual", run_type: "chain", inputs: { a: 1 }, project_name: projectName,
      start_time: Date.now(),
    });
    await client.updateRun(id, { outputs: { b: 2 }, end_time: Date.now() + 5 });
    await flush();
    const detail = await wait("the manual run", async () => {
      const d = await api("GET", `/runs/${id}`);
      return JSON.stringify(value(d, "outputs")) === '{"b":2}' && d;
    });
    assert(JSON.stringify(value(detail, "inputs")) === '{"a":1}', "inputs");
  },
  "j04-projects": async () => {
    const name = project("j04");
    const created = await client.createProject({ projectName: name });
    const read = await client.readProject({ projectName: name });
    assert(read.id === created.id, "read by name");
    await client.deleteProject({ projectName: name });
    const response = await fetch(`${endpoint}/api/v1/projects/${created.id}`);
    assert(response.status === 404, `deleted project answers ${response.status}`);
  },
  "j05-datasets-examples": async () => {
    const dataset = await client.createDataset(project("j05"));
    const inputs = [0, 1, 2].map((i) => ({ q: `q${i}` }));
    const outputs = [0, 1, 2].map((i) => ({ a: `a${i}` }));
    try {
      await client.createExamples(
        inputs.map((input, i) => ({ inputs: input, outputs: outputs[i], dataset_id: dataset.id })),
      );
    } catch (error) {
      await client.createExamples({ inputs, outputs, datasetId: dataset.id });
    }
    const listed = [];
    for await (const example of client.listExamples({ datasetId: dataset.id })) listed.push(example);
    assert(listed.map((e) => e.inputs.q).sort().join() === "q0,q1,q2", "examples");
    const served = await api("GET", `/datasets/${dataset.id}/examples`);
    assert(served.items.length === 3, "served examples");
  },
  "j12-feedback": async () => {
    const projectName = project("j12");
    const scored = traceable(async () => 1, { name: "scored", client, project_name: projectName });
    await scored();
    await flush();
    const id = (await runsOf(projectName, 1))[0].id;
    const created = await client.createFeedback(id, "correctness", { score: 0.5, comment: "ok" });
    const read = await wait("the feedback", () => client.readFeedback(created.id));
    assert(read.key === "correctness" && read.score === 0.5, "feedback read");
    const served = await api("GET", `/feedback?run_id=${id}`);
    assert(served.items.length === 1, "served feedback");
    await client.deleteFeedback(created.id);
  },
  "j06-evaluate-with-a-code-evaluator": async () => {
    let evaluate;
    try {
      ({ evaluate } = await import("langsmith/evaluation"));
    } catch (error) {
      throw new Unsupported("langsmith/evaluation");
    }
    const dataset = await client.createDataset(project("j06"));
    try {
      await client.createExamples([
        { inputs: { q: "q1" }, outputs: { a: "a1" }, dataset_id: dataset.id },
        { inputs: { q: "q2" }, outputs: { a: "a2" }, dataset_id: dataset.id },
      ]);
    } catch (error) {
      await client.createExamples({
        inputs: [{ q: "q1" }, { q: "q2" }], outputs: [{ a: "a1" }, { a: "a2" }],
        datasetId: dataset.id,
      });
    }
    const exact = (run, example) => ({
      key: "exact", score: Number(run.outputs.a === example.outputs.a),
    });
    const results = await evaluate((inputs) => ({ a: inputs.q.replace("q", "a") }), {
      data: dataset.name, evaluators: [exact], client, maxConcurrency: 1,
    });
    await flush();
    const name = results.experimentName;
    const experiment = await wait("the experiment", async () =>
      (await api("GET", "/projects")).items.filter((p) => p.name === name),
    );
    const runs = await wait("the target runs", async () => {
      const page = await api("POST", "/runs/query", {
        project_ids: [experiment[0].id], is_root: true, limit: 50,
        time_range: { from: "2000-01-01T00:00:00Z", to: "2100-01-01T00:00:00Z" },
      });
      return page.items.length === 2 && page.items;
    });
    for (const run of runs) {
      const scores = await wait("the exact feedback", async () =>
        (await api("GET", `/feedback?run_id=${run.id}`)).items.filter((f) => f.key === "exact"),
      );
      assert(scores.length === 1 && scores[0].score === 1, "exact score");
    }
  },
};

for (const [name, check] of Object.entries(checks).sort()) {
  const started = Date.now();
  try {
    await check();
    results[name] = { status: "passed" };
  } catch (error) {
    results[name] = error instanceof Unsupported
      ? { status: "unsupported", missing: error.message }
      : { status: "failed", error: String(error?.stack ?? error).slice(0, 600) };
  }
  results[name].seconds = (Date.now() - started) / 1000;
}
writeFileSync(
  args.out,
  JSON.stringify({ sdk: "langsmith-js", version, node: process.version, checks: results }, null, 2),
);
process.exit(Object.values(results).some((r) => r.status === "failed") ? 1 : 0);
