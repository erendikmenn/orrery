// The quality screens in a real browser against a real orrery: Traces and its bulk actions,
// datasets, evaluators, rules, experiments, the comparison and review queues, each reading
// data made through the real SDK and API. scripts/ui-e2e.sh starts all of it and sets the
// variables; without them the tests are skipped. The tests work in a workspace of their own,
// so the order of the test files on the shared stack does not matter. No model is called: a
// provider here is a server local to the test, reached through a stored credential.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { after, before, test } from "node:test";

import { Client, RunTree } from "langsmith";
import { evaluate } from "langsmith/evaluation";
import { chromium } from "playwright-core";

const endpoint = process.env.ORRERY_UI_E2E_ENDPOINT;
const authEndpoint = process.env.ORRERY_UI_E2E_AUTH_ENDPOINT;
const shots = process.env.ORRERY_UI_E2E_SHOTS;
const skip = endpoint ? false : "ORRERY_UI_E2E_ENDPOINT is not set; run `just ui-e2e`";

const THEMES = [
  ["paper", "light"],
  ["night", "dark"],
];
const WIDTHS = [
  ["1360", { width: 1360, height: 860 }],
  ["360", { width: 360, height: 780 }],
];

const suffix = randomUUID().slice(0, 8);
const projectName = `quality-${suffix}`;
const OK_RUNS = 12;

// What the seed makes, for the tests to read.
const made = {};
let browser;
let provider;
let sdk;
/** The workspace's API key, kept out of test arguments that a failure message could print. */
let workspaceKey;

async function until(check, what, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    try {
      last = await check();
      if (last) {
        return last;
      }
    } catch (error) {
      last = error;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  assert.fail(`${what}: ${last instanceof Error ? last.message : JSON.stringify(last)}`);
}

async function call(path, { method, body, expect = 200, workspaceId = made.workspaceId } = {}) {
  const headers = { accept: "application/json" };
  if (workspaceId) {
    headers["x-workspace-id"] = workspaceId;
  }
  if (body !== undefined) {
    headers["content-type"] = "application/json";
  }
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method: method ?? (body === undefined ? "GET" : "POST"),
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  assert.equal(response.status, expect, `${path}: ${text}`);
  return text === "" ? undefined : JSON.parse(text);
}

/** Answers every chat completion with an object a judge's output schema accepts. */
async function startProvider() {
  const local = { calls: 0, baseUrl: "" };
  local.server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => {
      body += chunk;
    });
    request.on("end", () => {
      local.calls += 1;
      const { model } = JSON.parse(body);
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: `chatcmpl-${local.calls}`,
          object: "chat.completion",
          created: 1,
          model,
          choices: [
            {
              index: 0,
              message: { role: "assistant", content: '{"quality":0.75,"why":"reads well"}' },
              finish_reason: "stop",
            },
          ],
          usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        }),
      );
    });
  });
  await new Promise((resolve) => local.server.listen(0, "127.0.0.1", resolve));
  local.baseUrl = `http://127.0.0.1:${local.server.address().port}/v1`;
  return local;
}

async function sendTrace(trace) {
  const startedAt = Date.now() - trace.agoMs;
  const run = new RunTree({
    name: trace.name,
    run_type: "llm",
    project_name: projectName,
    client: sdk,
    tracingEnabled: true,
    inputs: { question: trace.name },
    start_time: startedAt,
    tags: trace.tags,
  });
  await run.postRun();
  if (trace.child) {
    const child = run.createChild({
      name: `${trace.name}-child`,
      run_type: "llm",
      inputs: { prompt: "inner" },
      start_time: startedAt + 1,
    });
    await child.postRun();
    await child.end({ text: "ok" }, undefined, startedAt + 2);
    await child.patchRun();
  }
  if (!trace.open) {
    const usage = { input_tokens: 5, output_tokens: 7, total_tokens: 12 };
    await run.end({ answer: "done", usage_metadata: usage }, trace.error, startedAt + 150);
    await run.patchRun();
  }
  return run;
}

async function rootRuns(limit = 100) {
  const page = await call("/runs/query", {
    body: {
      project_ids: [made.projectId],
      time_range: {
        from: new Date(Date.now() - 2 * 3_600_000).toISOString(),
        to: new Date(Date.now() + 60_000).toISOString(),
      },
      root_only: true,
      limit,
    },
  });
  return page.items;
}

const chatTarget = () => ({
  kind: "chat_completion",
  provider_credential_id: made.credential.id,
  model: "local-model",
  messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
});

async function finished(experimentId, runCount) {
  await until(
    async () => {
      const body = await call(`/experiments/${experimentId}`);
      return body.progress?.state === "finished" && body.aggregates.run_count === runCount;
    },
    "the experiment finishes",
    120_000,
  );
}

/** One real thing behind every screen, made through the SDK where the SDK can. */
async function seed() {
  const workspace = await call("/workspaces", {
    body: { name: `quality-${suffix}` },
    expect: 201,
    workspaceId: null,
  });
  made.workspaceId = workspace.id;
  const key = await call("/api-keys", { body: { name: "quality" }, expect: 201 });
  workspaceKey = key.key;
  sdk = new Client({ apiUrl: `${authEndpoint}/langsmith`, apiKey: workspaceKey });
  const empty = await call("/workspaces", {
    body: { name: `quality-empty-${suffix}` },
    expect: 201,
    workspaceId: null,
  });
  made.emptyWorkspaceId = empty.id;

  for (let index = 0; index < OK_RUNS; index += 1) {
    await sendTrace({ name: `run-${String(index).padStart(2, "0")}`, agoMs: 60_000 + index * 1000 });
  }
  await sendTrace({ name: "run-failed", agoMs: 40_000, error: "deliberate failure" });
  await sendTrace({ name: "run-open", agoMs: 30_000, open: true });
  const parent = await sendTrace({ name: "run-parent", agoMs: 20_000, child: true });
  await sdk.awaitPendingTraceBatches();
  const project = await until(async () => {
    const page = await call(`/projects?name_contains=${encodeURIComponent(projectName)}`);
    return page.items.find((item) => item.name === projectName);
  }, "the project is created");
  made.projectId = project.id;
  await until(
    async () => (await rootRuns()).length === OK_RUNS + 3,
    "every trace can be read",
  );
  made.replay = await call("/replays", {
    body: { trace_id: parent.trace_id, run_id: parent.id, inputs: { question: "another" } },
    expect: 201,
  });

  // A dataset through the SDK, with a second version and a tag on the first.
  const dataset = await sdk.createDataset(`quality-data-${suffix}`, {
    description: "Questions the agent should answer",
  });
  made.dataset = dataset;
  made.examples = await sdk.createExamples([
    { dataset_id: dataset.id, inputs: { question: "first" }, outputs: { answer: "1" }, split: "base" },
    { dataset_id: dataset.id, inputs: { question: "second" }, outputs: { answer: "2" }, split: "base" },
  ]);
  await call(`/datasets/${dataset.id}/tags/baseline`, { method: "PUT", body: { version: 1 } });
  await call(`/datasets/${dataset.id}/examples`, {
    body: { examples: [{ inputs: { question: "third" }, outputs: { answer: "3" } }] },
    expect: 201,
  });

  made.credential = await call("/provider-credentials", {
    expect: 201,
    body: {
      name: `local-${suffix}`,
      provider: "openai_compatible",
      base_url: provider.baseUrl,
      api_key: "not-a-real-key",
      default_model: "local-model",
    },
  });
  made.codeEvaluator = await call("/evaluators", {
    expect: 201,
    body: {
      name: `quality_code_${suffix}`,
      kind: "code",
      config: { source: "def evaluate(run, example):\n    return {'key': 'length', 'score': 1}\n" },
      feedback_keys: ["length"],
    },
  });
  await call(`/evaluators/${made.codeEvaluator.id}`, {
    method: "PUT",
    body: {
      name: made.codeEvaluator.name,
      kind: "code",
      config: { source: "def evaluate(run, example):\n    return {'key': 'length', 'score': 2}\n" },
      feedback_keys: ["length"],
    },
  });
  made.judge = await call("/evaluators", {
    expect: 201,
    body: {
      name: `quality_judge_${suffix}`,
      kind: "llm_judge",
      provider_credential_id: made.credential.id,
      config: {
        model: "local-model",
        messages: [{ role: "user", content: "Grade {{ outputs }}" }],
        output_schema: {
          type: "object",
          properties: { quality: { type: "number" }, why: { type: "string" } },
          required: ["quality", "why"],
        },
        comment_field: "why",
      },
    },
  });
  made.rule = await call("/evaluator-rules", {
    expect: 201,
    body: {
      name: `quality_rule_${suffix}`,
      evaluator_id: made.codeEvaluator.id,
      target_kind: "project",
      project_id: made.projectId,
      sampling_rate: 1,
      grace_seconds: 0,
      enabled: true,
    },
  });

  const startExperiment = (name) =>
    call("/experiments", {
      expect: 202,
      body: {
        name,
        dataset_id: dataset.id,
        evaluator_ids: [made.codeEvaluator.id],
        target: chatTarget(),
      },
    });
  made.baseline = await startExperiment(`quality-base-${suffix}`);
  made.second = await startExperiment(`quality-next-${suffix}`);
  await finished(made.baseline.id, 3);
  await finished(made.second.id, 3);

  // The SDK's own runner: a local target and a local evaluator, and no model.
  const results = await evaluate(
    (inputs) => ({ answer: String(inputs.question).toUpperCase() }),
    {
      data: dataset.name,
      evaluators: [() => ({ key: "length", score: 3 })],
      experimentPrefix: `quality-sdk-${suffix}`,
      client: sdk,
    },
  );
  await sdk.awaitPendingTraceBatches();
  made.sdkExperimentName = results.experimentName;
  made.sdkExperiment = await until(async () => {
    const page = await call(`/experiments?dataset_id=${dataset.id}&limit=50`);
    return page.items.find((item) => item.name === results.experimentName);
  }, "the SDK experiment is listed");

  await call(`/feedback-configs/rubric_${suffix}`, {
    method: "PUT",
    body: { config: { type: "continuous", min: 0, max: 1 } },
  });
  const runs = await rootRuns();
  made.reviewRunIds = runs.map((run) => run.id);
  made.queue = await call("/annotation-queues", {
    expect: 201,
    body: {
      name: `quality-queue-${suffix}`,
      rubric_items: [{ feedback_key: `rubric_${suffix}`, required: true }],
    },
  });
  await call(`/annotation-queues/${made.queue.id}/items`, {
    expect: 201,
    body: { run_ids: made.reviewRunIds },
  });
}

before(async () => {
  if (skip) {
    return;
  }
  if (shots) {
    mkdirSync(shots, { recursive: true });
  }
  provider = await startProvider();
  await seed();
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
  provider?.server.close();
});

/** A fresh page, with everything it did wrong gathered for `closePage`. */
async function openPage(origin, options = {}) {
  const context = await browser.newContext({
    viewport: { width: 1360, height: 860 },
    colorScheme: "light",
    ...options,
  });
  // With nothing chosen the app is paper. A test that asks for the browser's dark look
  // chooses System, which is what follows the browser.
  if (options.colorScheme === "dark") {
    await context.addInitScript(() => {
      if (window.localStorage.getItem("orrery.theme") === null) {
        window.localStorage.setItem("orrery.theme", "system");
      }
    });
  }
  // A violation of the content security policy is an event in the page, whatever the console
  // says of it; this logs it in the words the listener below looks for.
  await context.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (event) => {
      console.error(
        `content security policy: ${event.effectiveDirective} blocked ${event.blockedURI}`,
      );
    });
  });
  const page = await context.newPage();
  const problems = [];
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  page.on("console", (message) => {
    const text = message.text();
    if (/content security policy|refused to/i.test(text)) {
      problems.push(`console: ${text}`);
    }
  });
  page.on("request", (request) => {
    if (new URL(request.url()).origin !== origin) {
      problems.push(`request to another origin: ${request.url()}`);
    }
  });
  page.problems = problems;
  return page;
}

async function closePage(page) {
  const problems = page.problems;
  await page.context().close();
  assert.deepEqual(problems, []);
}

async function shot(page, name) {
  if (shots) {
    await page.screenshot({ path: join(shots, `${name}.png`) });
  }
}

const w = (path) => `${endpoint}/w/${made.workspaceId}${path}`;
const traces = (page) => page.getByRole("table", { name: "Traces" });
const picker = (form, label) =>
  form.locator("label", { hasText: new RegExp(`^${label}`) }).locator("select");
const dialogClosed = (page) =>
  until(() => page.evaluate(() => !document.querySelector("dialog[open]")), "the dialog closes");

/** Neither the document nor the main column nor an open dialog scrolls sideways. */
const sidewaysScroll = (page) =>
  page.evaluate(() =>
    [document.scrollingElement, document.querySelector("main"), ...document.querySelectorAll("dialog[open]")]
      .filter((element) => element && element.scrollWidth > element.clientWidth)
      .map((element) => `${element.tagName}: ${element.scrollWidth} > ${element.clientWidth}`),
  );

/** From the top of the page, each stop Tab reaches shows the focus ring of section 2.6. */
async function focusRings(page, label) {
  for (let stop = 0; stop < 8; stop += 1) {
    await page.keyboard.press("Tab");
    const seen = await page.evaluate(() => {
      const element = document.activeElement;
      if (!element || element === document.body) {
        return null;
      }
      // A link that opens its whole row shows its ring on the row: section 2.6, DataTable.
      const row = element.closest('[role="row"]');
      const opensRow = row?.matches(":has(a:focus-visible)") && getComputedStyle(element).outlineStyle === "none";
      const style = getComputedStyle(opensRow ? row : element);
      const box = element.getBoundingClientRect();
      return {
        name: `${element.tagName} ${(element.textContent ?? "").slice(0, 30)}`,
        ring: style.outlineStyle,
        width: style.outlineWidth,
        drawn: box.width > 0 && box.height > 0,
      };
    });
    if (seen === null) {
      return;
    }
    assert.equal(seen.ring, "solid", `${label}: the ring on ${seen.name}`);
    assert.equal(seen.width, "2px", `${label}: the ring's width on ${seen.name}`);
    assert.ok(seen.drawn, `${label}: ${seen.name} has a size`);
  }
}

/** Controls in the main column under the 44 px of section 2.6; a link in running text is exempt. */
const smallTargets = (page) =>
  page.evaluate(() => {
    const selector =
      "main a[href], main button, main select, main textarea, " +
      "main input:not([type=checkbox]):not([type=radio])";
    return [...document.querySelectorAll(selector)]
      .filter((element) => getComputedStyle(element).display !== "inline")
      .map((element) => ({ element, box: element.getBoundingClientRect() }))
      .filter(({ box }) => box.width > 1 && box.height > 1 && Math.min(box.width, box.height) < 43.5)
      .map(
        ({ element, box }) =>
          `${element.tagName} "${(element.textContent ?? "").trim().slice(0, 30)}" ` +
          `${Math.round(box.width)}x${Math.round(box.height)}`,
      );
  });

/** Colours on the page that are none of the tokens of section 2.2, in this theme. */
const strayColours = (page) =>
  page.evaluate(() => {
    const probe = document.createElement("span");
    document.body.append(probe);
    const allowed = new Set(["rgba(0, 0, 0, 0)", "transparent"]);
    for (const token of [
      "bg", "panel", "side", "ink", "muted", "line", "hover", "sel", "bar", "mark", "wash", "accent",
      "soft",
    ]) {
      probe.style.color = `var(--${token})`;
      allowed.add(getComputedStyle(probe).color);
    }
    probe.remove();
    const stray = new Set();
    for (const element of document.querySelectorAll("body, body *")) {
      const style = getComputedStyle(element);
      const box = element.getBoundingClientRect();
      if (box.width === 0 || box.height === 0 || style.visibility === "hidden") {
        continue;
      }
      const colours = [style.color, style.backgroundColor];
      for (const side of ["Top", "Right", "Bottom", "Left"]) {
        if (style[`border${side}Style`] !== "none" && style[`border${side}Width`] !== "0px") {
          colours.push(style[`border${side}Color`]);
        }
      }
      for (const colour of colours) {
        if (!allowed.has(colour)) {
          stray.add(`${colour} on ${element.tagName}`);
        }
      }
    }
    return [...stray];
  });

/** What is drawn in accent or soft, the "look here" of section 2.2. The ring is an outline. */
const attention = (page) =>
  page.evaluate(() => {
    const probe = document.createElement("span");
    document.body.append(probe);
    probe.style.color = "var(--accent)";
    const accent = getComputedStyle(probe).color;
    probe.style.color = "var(--soft)";
    const soft = getComputedStyle(probe).color;
    probe.remove();
    return [...document.querySelectorAll("main, main *")]
      .filter((element) => {
        const style = getComputedStyle(element);
        return style.color === accent || style.backgroundColor === soft;
      })
      .map((element) => (element.textContent ?? "").trim().slice(0, 40));
  });

test("quality: the guards catch a request elsewhere, a blocked fetch and a script error", { skip }, async () => {
  const open = async () => {
    const page = await openPage(endpoint);
    await page.goto(w("/datasets"));
    await page.getByRole("heading", { name: "Datasets", exact: true }).waitFor();
    return page;
  };

  // The policy stops a fetch before it is a request, so this one leaves by navigation.
  const elsewhere = await open();
  await elsewhere.route("http://elsewhere.invalid/**", (route) =>
    route.fulfill({ body: "<p>x</p>" }),
  );
  await elsewhere.evaluate(() => window.location.assign("http://elsewhere.invalid/page"));
  await elsewhere.waitForURL("http://elsewhere.invalid/page");
  await assert.rejects(closePage(elsewhere), /request to another origin: http:\/\/elsewhere\.invalid/);

  const blocked = await open();
  await blocked.evaluate(() => fetch("http://elsewhere.invalid/data").catch(() => undefined));
  await until(() => blocked.problems.length > 0, "the policy's refusal is noticed");
  await assert.rejects(closePage(blocked), /content security policy: connect-src blocked/);

  const thrown = await open();
  await thrown.evaluate(() => {
    setTimeout(() => {
      throw new Error("deliberate error in a test");
    });
  });
  await until(() => thrown.problems.length > 0, "the error is noticed");
  await assert.rejects(closePage(thrown), /page error: deliberate error in a test/);
});

/** Each screen, with what shows it has read the real data. `calm` screens have nothing to flag. */
const screens = () => [
  {
    name: "traces",
    path: `/p/${made.projectId}/traces`,
    ready: (page) => traces(page).getByRole("link", { name: "run-failed" }).waitFor(),
  },
  {
    name: "datasets",
    calm: true,
    path: "/datasets",
    ready: (page) => page.getByRole("link", { name: made.dataset.name, exact: true }).waitFor(),
  },
  {
    name: "dataset",
    calm: true,
    path: `/datasets/${made.dataset.id}`,
    ready: (page) => page.getByRole("table", { name: "Examples" }).getByText("third").waitFor(),
  },
  {
    name: "dataset-tag",
    calm: true,
    path: `/datasets/${made.dataset.id}?tag=baseline`,
    ready: async (page) => {
      await page.locator("main output").first().getByText("tag baseline").waitFor();
      await page.getByRole("table", { name: "Examples" }).getByText("first").waitFor();
    },
  },
  {
    name: "example",
    calm: true,
    path: `/datasets/${made.dataset.id}/examples/${made.examples[0].id}`,
    ready: (page) => page.getByRole("region", { name: "Inputs", exact: true }).getByText("first").waitFor(),
  },
  {
    name: "evaluators",
    calm: true,
    path: "/evaluators",
    ready: (page) => page.getByRole("link", { name: made.judge.name, exact: true }).waitFor(),
  },
  {
    name: "evaluator-new",
    calm: true,
    path: "/evaluators/new",
    ready: (page) => page.getByRole("form", { name: "Create evaluator" }).getByLabel("Output schema").waitFor(),
  },
  {
    name: "evaluator-code",
    calm: true,
    path: `/evaluators/${made.codeEvaluator.id}`,
    ready: (page) => page.getByRole("region", { name: "Source" }).getByText("'score': 2").waitFor(),
  },
  {
    name: "evaluator-judge",
    calm: true,
    path: `/evaluators/${made.judge.id}`,
    ready: (page) => page.getByRole("region", { name: "Messages" }).getByText("Grade").waitFor(),
  },
  {
    name: "rules",
    calm: true,
    path: "/rules",
    ready: (page) => page.getByRole("link", { name: made.rule.name, exact: true }).waitFor(),
  },
  {
    name: "rule-new",
    calm: true,
    path: "/rules?create=true",
    ready: (page) => page.getByRole("form", { name: "Create rule" }).getByLabel("Name", { exact: true }).waitFor(),
  },
  {
    name: "rule",
    calm: true,
    path: `/rules/${made.rule.id}`,
    ready: (page) => page.getByRole("region", { name: "Keeping up" }).getByText("Watermark lag").waitFor(),
  },
  {
    name: "experiments",
    calm: true,
    path: "/experiments",
    ready: (page) => page.getByRole("link", { name: made.sdkExperimentName, exact: true }).waitFor(),
  },
  {
    name: "experiment-new",
    calm: true,
    path: `/experiments/new?dataset=${made.dataset.id}`,
    ready: (page) => picker(page.getByRole("form", { name: "Start experiment" }), "Credential").waitFor(),
  },
  {
    name: "experiment",
    calm: true,
    path: `/experiments/${made.baseline.id}`,
    ready: async (page) => {
      await page.getByRole("heading", { name: made.baseline.name, exact: true }).waitFor();
      await page.getByRole("table", { name: "Results" }).getByText("reads well").first().waitFor();
    },
  },
  {
    name: "experiment-sdk",
    calm: true,
    path: `/experiments/${made.sdkExperiment.id}`,
    ready: async (page) => {
      await page.getByRole("heading", { name: made.sdkExperimentName, exact: true }).waitFor();
      await page.getByRole("table", { name: "Results" }).getByText("FIRST").first().waitFor();
    },
  },
  {
    name: "comparison",
    calm: true,
    path: `/experiments/compare?ids=${made.baseline.id},${made.second.id}`,
    ready: (page) => page.getByRole("table", { name: "Comparison" }).getByRole("row").nth(3).waitFor(),
  },
  {
    name: "queues",
    calm: true,
    path: "/queues",
    ready: (page) => page.getByRole("link", { name: made.queue.name, exact: true }).waitFor(),
  },
  {
    name: "queue-new",
    calm: true,
    path: "/queues?create=true",
    ready: (page) => page.getByRole("form", { name: "New review queue" }).getByRole("button", { name: "Add rubric item" }).waitFor(),
  },
  {
    name: "queue",
    calm: true,
    path: `/queues/${made.queue.id}`,
    ready: (page) => page.getByRole("table", { name: "Items" }).getByRole("row").nth(3).waitFor(),
  },
  {
    name: "review",
    path: `/queues/${made.queue.id}/review`,
    ready: async (page) => {
      await page.getByRole("form", { name: "Review" }).getByRole("button", { name: "Submit" }).waitFor();
      await page.getByRole("main").getByText("Loading the run ...").waitFor({ state: "hidden" });
    },
  },
  {
    name: "replay",
    calm: true,
    path: `/traces/${made.replay.trace_id}/replays/${made.replay.id}`,
    ready: (page) => page.getByText(/^Waiting for the agent/).waitFor(),
  },
  {
    name: "settings",
    calm: true,
    path: "/settings/general",
    ready: (page) => page.getByRole("heading", { name: "Settings", exact: true }).waitFor(),
  },
];

test("quality: every screen reads real data, fits, shows its focus ring and keeps to the tokens, in both themes and both widths", { skip }, async () => {
  const failures = [];
  for (const screen of screens()) {
    for (const [theme, colorScheme] of THEMES) {
      for (const [width, viewport] of WIDTHS) {
        const label = `${screen.name} ${theme} ${width}`;
        const page = await openPage(endpoint, { viewport, colorScheme });
        try {
          await page.goto(w(screen.path));
          await screen.ready(page);
          assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
          await shot(page, `${screen.name}-${theme}-${width}`);
          const sideways = await sidewaysScroll(page);
          assert.deepEqual(sideways, [], `${label}: no sideways scroll`);
          assert.deepEqual(await strayColours(page), [], `${label}: only the tokens`);
          if (screen.calm) {
            assert.deepEqual(await attention(page), [], `${label}: nothing asks for attention`);
          }
          if (width === "360") {
            assert.deepEqual(await smallTargets(page), [], `${label}: 44 px targets`);
          }
          await focusRings(page, label);
          await closePage(page);
        } catch (error) {
          failures.push(`${label}: ${error.message}`);
          await page.context().close().catch(() => undefined);
        }
      }
    }
  }
  assert.deepEqual(failures, []);
});

test("quality: an empty workspace says so on every list, and an unknown id reads as not found", { skip }, async () => {
  const empty = [
    ["datasets", "No datasets yet"],
    ["evaluators", "No evaluators yet"],
    ["rules", "No rules yet"],
    ["experiments", "No experiments yet"],
    ["queues", "No review queues yet"],
  ];
  for (const [theme, colorScheme] of THEMES) {
    for (const [path, title] of empty) {
      const page = await openPage(endpoint, { colorScheme });
      await page.goto(`${endpoint}/w/${made.emptyWorkspaceId}/${path}`);
      await page.getByRole("main").getByText(title).waitFor();
      await shot(page, `empty-${path}-${theme}`);
      await closePage(page);
    }
  }

  const unknown = randomUUID();
  // A thing of this workspace is unknown from another one.
  const elsewhere = `${endpoint}/w/${made.emptyWorkspaceId}`;
  const gone = [
    w(`/datasets/${unknown}`),
    `${elsewhere}/datasets/${made.dataset.id}`,
    w(`/datasets/${made.dataset.id}/examples/${unknown}`),
    w(`/evaluators/${unknown}`),
    `${elsewhere}/evaluators/${made.judge.id}`,
    w(`/rules/${unknown}`),
    `${elsewhere}/rules/${made.rule.id}`,
    w(`/experiments/${unknown}`),
    `${elsewhere}/experiments/${made.baseline.id}`,
    w(`/queues/${unknown}`),
    `${elsewhere}/queues/${made.queue.id}`,
    w(`/queues/${unknown}/review`),
  ];
  for (const url of gone) {
    const page = await openPage(endpoint);
    await page.goto(url);
    await page.getByRole("main").getByText(/not found/i).first().waitFor();
    await closePage(page);
  }

  // The comparison finds which id is gone, and offers to drop it.
  const page = await openPage(endpoint);
  await page.goto(w(`/experiments/compare?ids=${made.baseline.id},${unknown}`));
  await page.getByRole("button", { name: /Remove .* from the comparison|Drop/ }).first().waitFor();
  await closePage(page);
});

/** Traces to a dataset, to an experiment over it, to a comparison with an SDK experiment. */
async function journey(label, options) {
  const name = `journey-${label}-${suffix}`;
  const journey = await call("/datasets", { body: { name }, expect: 201 });
  const page = await openPage(endpoint, options);
  await page.goto(w(`/p/${made.projectId}/traces`));
  await traces(page).getByRole("link", { name: "run-00" }).waitFor();

  await page.getByRole("button", { name: "Select", exact: true }).click();
  for (const run of ["run-00", "run-01"]) {
    await traces(page).getByRole("row").filter({ hasText: run }).getByRole("checkbox").check();
  }
  await page.getByRole("main").getByText("2 selected").waitFor();
  await page.getByRole("button", { name: "Add to dataset", exact: true }).click();
  const form = page.getByRole("dialog", { name: "Add to dataset" });
  await form.getByLabel("Dataset").selectOption(journey.id);
  await form.getByRole("button", { name: "Add to dataset" }).click();
  await page.getByRole("link", { name }).click();

  const table = page.getByRole("table", { name: "Examples" });
  await table.getByText("run-00").waitFor();
  await table.getByText("run-01").waitFor();

  // The dataset's example names the run it came from.
  await table.getByRole("row").filter({ hasText: "run-00" }).getByRole("link").click();
  await page.getByRole("region", { name: "Inputs", exact: true }).getByText("run-00").waitFor();
  const source = page.getByRole("main").locator('a[href*="/traces/"]').first();
  await source.waitFor();
  assert.match((await source.getAttribute("href")) ?? "", /\?step=/, "the example links to its run");
  await page.goBack();
  await table.getByText("run-00").waitFor();

  // The dataset page leads to an experiment over it.
  await page.getByRole("button", { name: "Experiments", exact: true }).click();
  await page.getByRole("region", { name: "Experiments" }).getByRole("link", { name: "New experiment" }).click();
  const start = page.getByRole("form", { name: "Start experiment" });
  await picker(start, "Credential").waitFor();
  assert.equal(await picker(start, "Dataset").inputValue(), journey.id);
  await picker(start, "Credential").selectOption(made.credential.id);
  await start.getByRole("checkbox", { name: made.codeEvaluator.name }).check();
  await start.getByLabel("Content of message 1").fill("Answer {{ inputs.question }}");
  const experimentName = `journey-exp-${label}-${suffix}`;
  await start.getByLabel("Name", { exact: true }).fill(experimentName);
  const before = provider.calls;
  await start.getByRole("button", { name: /^Start experiment \(spends money/ }).click();
  await page.getByRole("heading", { name: experimentName, exact: true }).waitFor();
  await until(
    async () => /finished/.test((await page.getByRole("region", { name: "Progress" }).locator("output").first().textContent()) ?? ""),
    "the experiment finishes",
    120_000,
  );
  assert.equal(provider.calls - before, 2, "one call per example");
  await shot(page, `journey-experiment-${label}`);
  assert.deepEqual(await sidewaysScroll(page), []);

  // An SDK run over the same dataset is a peer in the comparison.
  const sdkRun = await evaluate((inputs) => ({ answer: String(inputs.question).length }), {
    data: name,
    evaluators: [() => ({ key: "length", score: 0 })],
    experimentPrefix: `journey-sdk-${label}-${suffix}`,
    client: sdk,
  });
  await sdk.awaitPendingTraceBatches();
  await page.getByRole("link", { name: "Compare", exact: true }).click();
  const compared = page.getByRole("table", { name: "Comparison" });
  await compared.waitFor();
  const peer = await until(async () => {
    const listed = await call(`/experiments?dataset_id=${journey.id}&limit=50`);
    return listed.items.find((item) => item.name === sdkRun.experimentName);
  }, "the SDK experiment is listed");
  await page.getByLabel("Add an experiment").selectOption(peer.id);
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await page.getByRole("region", { name: sdkRun.experimentName }).waitFor();
  await until(async () => (await compared.getByRole("row").count()) === 3, "a head and two examples");
  await page.getByRole("region", { name: experimentName }).getByText("baseline", { exact: true }).waitFor();
  await shot(page, `journey-comparison-${label}`);
  assert.deepEqual(await sidewaysScroll(page), []);

  // The experiment of the SDK's runner offers nothing the server would run.
  await page.goto(w(`/experiments/${peer.id}`));
  await page.getByRole("heading", { name: sdkRun.experimentName, exact: true }).waitFor();
  await page.getByRole("table", { name: "Results" }).getByRole("row").nth(2).waitFor();
  assert.equal(await page.getByRole("button", { name: "Retry failed" }).count(), 0);
  assert.equal(await page.getByRole("button", { name: "Cancel run" }).count(), 0);

  // The list, filtered from the dataset, reads both.
  await page.goto(w(`/experiments?dataset=${journey.id}`));
  const list = page.getByRole("table", { name: "Experiments" });
  await list.getByRole("link", { name: experimentName, exact: true }).waitFor();
  await list.getByRole("link", { name: sdkRun.experimentName, exact: true }).waitFor();
  await closePage(page);
}

test("quality: runs picked on Traces become a dataset, an experiment over it and a comparison with an SDK experiment", { skip }, async () => {
  await journey("paper", { colorScheme: "light" });
});

test("quality: the same journey holds on a phone in the night theme", { skip }, async () => {
  await journey("night", { viewport: { width: 360, height: 780 }, colorScheme: "dark" });
});

test("quality: a rule made in the form evaluates a trace sent after it", { skip }, async () => {
  const name = `online-${suffix}`;
  const scoring = await call("/evaluators", {
    expect: 201,
    body: {
      name: `online_${suffix}`,
      kind: "code",
      config: { source: "def evaluate(run, example):\n    return {'key': 'online', 'score': 7}\n" },
      feedback_keys: ["online"],
    },
  });
  const page = await openPage(endpoint);
  await page.goto(w(`/rules?create=true&evaluator=${scoring.id}`));
  const form = page.getByRole("form", { name: "Create rule" });
  await picker(form, "Evaluator").waitFor();
  assert.equal(await picker(form, "Evaluator").inputValue(), scoring.id);
  await form.getByLabel("Name", { exact: true }).fill(name);
  await picker(form, "Project").selectOption({ label: projectName });
  await form.getByLabel("Grace period (seconds)").fill("0");
  await form.getByRole("button", { name: "Create rule" }).click();
  await page.getByRole("heading", { name, exact: true }).waitFor();

  // A trace sent now is what the rule meets; one that stays open is not evaluated yet.
  const run = await sendTrace({ name: "after-the-rule", agoMs: 100 });
  await sdk.awaitPendingTraceBatches();
  const succeeded = () =>
    page.getByRole("region", { name: "Keeping up" }).locator("div", { hasText: /^Succeeded/ }).locator("dd").innerText();
  await until(
    async () => {
      await page.reload();
      await page.getByRole("region", { name: "Keeping up" }).getByText("Watermark lag").waitFor();
      return Number(await succeeded()) >= 1;
    },
    "the rule's job succeeds",
    150_000, // A row visible after the fresh scan waits for the settle scan: 120 s and a tick (ADR 0016).
  );

  // The score the page counted is one the SDK reads off the run.
  const feedback = await until(async () => {
    const found = [];
    for await (const item of sdk.listFeedback({ runIds: [run.id], feedbackKeys: ["online"] })) {
      found.push(item);
    }
    return found.length > 0 ? found : null;
  }, "the rule's feedback can be read");
  assert.equal(feedback[0].score, 7);

  // From the evaluator's page the rule is listed.
  await page.goto(w(`/evaluators/${scoring.id}`));
  await page.getByRole("region", { name: "Rules" }).getByRole("link", { name, exact: true }).waitFor();
  await closePage(page);
});

test("quality: a review writes feedback the SDK reads, and copies the run to a dataset", { skip }, async () => {
  const [runId] = made.reviewRunIds.slice(-1);
  const name = `reviewed-${suffix}`;
  const target = await call("/datasets", { body: { name }, expect: 201 });
  const queue = await call("/annotation-queues", {
    expect: 201,
    body: {
      name: `review-copy-${suffix}`,
      rubric_items: [{ feedback_key: `rubric_${suffix}`, required: true }],
    },
  });
  await call(`/annotation-queues/${queue.id}/items`, { expect: 201, body: { run_ids: [runId] } });

  const page = await openPage(endpoint, { viewport: { width: 360, height: 780 } });
  await page.goto(w(`/queues/${queue.id}/review`));
  const review = page.getByRole("form", { name: "Review" });
  await review.getByLabel("Score (0 to 1)").fill("0.25");
  await review.getByRole("checkbox", { name: "Add this run to a dataset" }).check();
  await picker(review, "Dataset").selectOption(target.id);
  assert.deepEqual(await sidewaysScroll(page), [], "the review fits the phone");
  await review.getByRole("button", { name: "Submit" }).click();
  await page.getByText("Nothing left to review").waitFor();

  const feedback = await until(async () => {
    const found = [];
    for await (const item of sdk.listFeedback({ runIds: [runId], feedbackKeys: [`rubric_${suffix}`] })) {
      found.push(item);
    }
    return found.length > 0 ? found : null;
  }, "the review's feedback can be read");
  assert.equal(feedback[0].score, 0.25);

  const examples = await until(async () => {
    const listed = await call(`/datasets/${target.id}/examples?limit=10`);
    return listed.items.length > 0 ? listed.items : null;
  }, "the copy lands in the dataset");
  assert.equal(examples[0].source_run_id, runId);
  await closePage(page);
});

test("quality: a judge tested from its page calls the provider local to the test and stores nothing", { skip }, async () => {
  const page = await openPage(endpoint);
  await page.goto(w(`/evaluators/${made.judge.id}`));
  await page.getByRole("button", { name: "Test", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Test evaluator" });
  await dialog.getByLabel("Project").selectOption({ label: projectName });
  await dialog.getByRole("radio").first().check();
  const before = provider.calls;
  await dialog.getByRole("button", { name: "Run test (spends money)" }).click();
  await dialog.getByText("Nothing was stored as feedback.").waitFor({ timeout: 90_000 });
  assert.equal(provider.calls - before, 1, "one call to the local provider");
  await dialog.getByText("reads well").waitFor();
  await dialog.getByText("0.75").waitFor();
  await shot(page, "judge-tested");
  await page.keyboard.press("Escape");
  await dialogClosed(page);
  await closePage(page);
});

test("quality: a trace without a root reads unknown in Traces, opens, cannot be picked, and is a rootless turn in its thread", { skip }, async () => {
  const project = `rootless-${suffix}`;
  const threadId = `thread-rootless-${suffix}`;
  const now = Date.now() - 20_000;
  const metadata = { extra: { metadata: { thread_id: threadId } } };

  // A rooted turn, so the thread is more than its rootless one.
  const rooted = new RunTree({
    name: "rooted-turn",
    run_type: "chain",
    project_name: project,
    client: sdk,
    tracingEnabled: true,
    inputs: { question: "rooted" },
    start_time: now - 5000,
    ...metadata,
  });
  await rooted.postRun();
  await rooted.end({ answer: "done" }, undefined, now - 4000);
  await rooted.patchRun();

  // Children whose root is never sent: the parent of their head was not delivered.
  const absentRoot = new RunTree({
    name: "never-sent-root",
    run_type: "chain",
    project_name: project,
    client: sdk,
    tracingEnabled: true,
    inputs: { question: "root" },
    start_time: now,
  });
  const head = absentRoot.createChild({ name: "child-head", run_type: "llm", start_time: now + 1, ...metadata });
  await head.postRun();
  await head.end({ text: "partial" }, undefined, now + 2);
  await head.patchRun();
  const failing = absentRoot.createChild({ name: "child-failed", run_type: "tool", start_time: now + 3 });
  await failing.postRun();
  await failing.end(undefined, "deliberate child failure", now + 4);
  await failing.patchRun();
  await sdk.awaitPendingTraceBatches();

  const created = await until(async () => {
    const page = await call(`/projects?name_contains=${encodeURIComponent(project)}`);
    return page.items.find((item) => item.name === project);
  }, "the rootless project is created");
  const timeRange = {
    from: new Date(Date.now() - 3_600_000).toISOString(),
    to: new Date(Date.now() + 60_000).toISOString(),
  };
  const traces = await until(async () => {
    const body = await call("/traces/query", {
      body: { project_ids: [created.id], time_range: timeRange, limit: 200 },
    });
    const rootless = body.items.find((item) => item.trace_id === absentRoot.id);
    return rootless?.error_run_count === 1 && body.items.length === 2 ? body.items : null;
  }, "the rootless trace can be read");
  const rootless = traces.find((item) => item.trace_id === absentRoot.id);
  assert.equal(rootless.root_state, "awaiting");
  assert.equal(rootless.status, null);

  // The row: unknown, never ok, with its state and its failure, and no box to tick.
  const page = await openPage(endpoint);
  await page.goto(w(`/p/${created.id}/traces`));
  const table = page.getByRole("table", { name: "Traces" });
  const row = table.getByRole("row").filter({ hasText: "child-head" });
  await row.getByText("root not received yet").waitFor();
  assert.equal(await row.getByRole("cell").nth(1).innerText(), "unknown\n1 failed");
  const failedWord = row.getByText("1 failed");
  assert.match((await failedWord.getAttribute("class")) ?? "", /text-accent/);
  const rootWord = row.getByText("root not received yet");
  assert.match((await rootWord.getAttribute("class")) ?? "", /text-muted/);
  await shot(page, "rootless-traces-row");

  // Select offers no box for it, and says why; the rooted row beside it can be ticked.
  await page.getByRole("button", { name: "Select", exact: true }).click();
  await page.getByText("Traces without a root cannot be selected.").waitFor();
  const box = table.getByRole("checkbox", { name: /^Select child-head: not available/ });
  assert.equal(await box.isDisabled(), true);
  const rootedRow = table.getByRole("row").filter({ hasText: "rooted-turn" });
  await rootedRow.getByRole("checkbox").check();
  assert.equal(await rootedRow.getByRole("checkbox").isChecked(), true);
  await page.getByRole("button", { name: "Select", exact: true }).click();

  // Its own page names the head from head_run_id, and says the root has not come.
  await table.getByRole("link", { name: "child-head" }).click();
  await page.getByRole("heading", { name: "child-head", exact: true }).waitFor();
  await page.getByText("root not received yet").waitFor();
  await page.getByText(/its status, latency, input and output are unknown/).waitFor();
  await shot(page, "rootless-trace-page");

  // In Threads: the rootless turn reads unknown, and the summary counts it apart.
  await page.goto(w(`/p/${created.id}/threads/${encodeURIComponent(threadId)}`));
  const turns = page.getByRole("list", { name: "Turns" });
  await turns.locator("li").first().waitFor();
  await until(async () => {
    const detail = await call(`/projects/${created.id}/threads/${encodeURIComponent(threadId)}`);
    return detail.thread.rootless_turn_count === 1;
  }, "the thread counts its rootless turn");
  const rootlessTurn = turns.locator("li").filter({ hasText: "child-head" });
  await rootlessTurn.getByText("root not received yet").waitFor();
  await rootlessTurn.getByText("unknown").first().waitFor();
  assert.equal(await rootlessTurn.getByText("ok", { exact: true }).count(), 0);
  await rootlessTurn.getByText("1 failed").waitFor();
  await shot(page, "rootless-thread-turn");

  await closePage(page);
});

test("quality: what the URL names survives a reload and the back button", { skip }, async () => {
  const reading = (page) => page.locator("main output").first();
  const views = [
    {
      path: `/datasets/${made.dataset.id}?version=1`,
      check: async (page) => {
        await reading(page).getByText("an older version, read-only").waitFor();
        await page.getByRole("table", { name: "Examples" }).getByText("second").waitFor();
        assert.equal(await page.getByRole("table", { name: "Examples" }).getByText("third").count(), 0);
      },
    },
    {
      path: `/evaluators/${made.codeEvaluator.id}?revision=1`,
      check: (page) => page.getByRole("region", { name: "Source" }).getByText("'score': 1").waitFor(),
    },
    {
      path: `/experiments?dataset=${made.dataset.id}`,
      check: (page) => page.getByRole("link", { name: made.baseline.name, exact: true }).waitFor(),
    },
    {
      path: `/experiments/compare?ids=${made.baseline.id},${made.second.id}`,
      check: (page) => page.getByRole("region", { name: made.second.name }).waitFor(),
    },
    {
      path: `/queues/${made.queue.id}?status=completed`,
      check: (page) => page.getByRole("main").getByText("No completed items").waitFor(),
    },
    {
      path: `/p/${made.projectId}/traces?status=error`,
      check: (page) => traces(page).getByRole("link", { name: "run-failed" }).waitFor(),
    },
  ];
  for (const view of views) {
    const page = await openPage(endpoint);
    await page.goto(w(view.path));
    await view.check(page);
    await page.reload();
    await view.check(page);
    assert.equal(new URL(page.url()).pathname + new URL(page.url()).search, new URL(w(view.path)).pathname + new URL(w(view.path)).search);
    await closePage(page);
  }

  const page = await openPage(endpoint);
  await page.goto(w(`/datasets/${made.dataset.id}?tag=baseline`));
  const examples = page.getByRole("table", { name: "Examples" });
  await examples.getByText("first").waitFor();
  await examples.getByRole("row").filter({ hasText: "first" }).getByRole("link").click();
  await page.getByRole("region", { name: "Inputs", exact: true }).waitFor();
  await page.goBack();
  await reading(page).getByText("tag baseline").waitFor();
  assert.match(page.url(), /tag=baseline/);
  await closePage(page);
});

test("quality: with an API key every list reads this workspace and a write lands", { skip }, async () => {
  const page = await openPage(authEndpoint);
  await page.goto(`${authEndpoint}/`);
  await page.getByLabel("API key").fill(workspaceKey);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  assert.ok(!page.url().includes(workspaceKey), "the key is not in the URL");

  const at = (path) => `${authEndpoint}/w/${made.workspaceId}${path}`;
  const reads = [
    ["/datasets", made.dataset.name],
    ["/evaluators", made.judge.name],
    ["/rules", made.rule.name],
    ["/experiments", made.baseline.name],
    ["/queues", made.queue.name],
  ];
  for (const [path, name] of reads) {
    await page.goto(at(path));
    await page.getByRole("link", { name, exact: true }).waitFor();
  }

  const name = `keyed-${suffix}`;
  await page.goto(at("/datasets"));
  await page.getByRole("button", { name: "Create dataset" }).first().click();
  const create = page.getByRole("dialog", { name: "Create dataset" });
  await create.getByLabel("Name").fill(name);
  await create.getByRole("button", { name: "Create dataset" }).click();
  await page.getByText("No examples yet").waitFor();
  const listed = await call(`/datasets?name_contains=${encodeURIComponent(name)}`);
  assert.equal(listed.items.length, 1, "the dataset landed in this workspace");
  assert.equal(await page.evaluate(() => JSON.stringify(localStorage).includes("orr_")), false);
  await closePage(page);
});
