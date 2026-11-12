// Stored content cannot run in the UI (X21, CWE-79): a corpus of markup, script and URL
// payloads goes in through the real SDK and API as trace names, inputs, outputs, errors,
// tags, metadata, thread ids, feedback, dataset examples, names of every kind and the
// comment of an LLM judge, and every screen that shows them is opened in headless
// Chromium. Each payload would record itself in `window.__xss` if it ran. No screen may
// have run one, raised a dialog, broken the content security policy, or hold an element
// the payloads would add; and each payload's text must be on the screens that show it,
// so a screen that showed nothing cannot pass. scripts/ui-e2e.sh starts the stack and sets
// the variables; without them the test is skipped. No model is called: the judge's
// provider is a server local to the test.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { createServer } from "node:http";
import { after, before, test } from "node:test";

import { Client, RunTree } from "langsmith";
import { chromium } from "playwright-core";

const endpoint = process.env.ORRERY_UI_E2E_ENDPOINT;
const authEndpoint = process.env.ORRERY_UI_E2E_AUTH_ENDPOINT;
const skip = endpoint ? false : "ORRERY_UI_E2E_ENDPOINT is not set; run `just ui-e2e`";

const suffix = randomUUID().slice(0, 8);
const projectName = `xss-${suffix}`;
const threadId = `xss-thread-${suffix}`;

/** Every payload records its number if it runs, by whichever way it would run. */
const ran = (n) => `(window.__xss=window.__xss||[]).push(${n})`;
const PAYLOADS = [
  `<img src=x onerror="${ran(0)}">`,
  `"><svg onload="${ran(1)}">`,
  `</script><script>${ran(2)}</script>`,
  `javascript:${ran(3)}`,
  `<a href="javascript:${ran(4)}">open</a>`,
  `<iframe srcdoc="<script>parent.${ran(5)}</script>"></iframe>`,
  `<math><mtext><table><mglyph><style><img src=x onerror="${ran(6)}">`,
  `<details open ontoggle="${ran(7)}">`,
  `{{constructor.constructor('${ran(8)}')()}}`,
  `[link](javascript:${ran(9)})`,
  `<base href="//evil.invalid/">`,
  `<meta http-equiv="refresh" content="0;url=javascript:${ran(11)}">`,
];
const corpus = PAYLOADS.join(" | ");
/** Elements none of the screens has; a payload would add them. */
const INJECTED =
  'img[src="x"], [onerror], [onload], [ontoggle], iframe, object, embed, base, ' +
  'meta[http-equiv], script:not([src]), a[href^="javascript:" i], form[action^="javascript:" i]';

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

/** A provider local to the test whose every answer carries the corpus: as the target's
 * output and as the judge's comment. */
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
              message: {
                role: "assistant",
                content: JSON.stringify({ quality: 0.5, why: corpus }),
              },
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

async function seed() {
  const workspace = await call("/workspaces", {
    body: { name: `xss-${suffix} ${PAYLOADS[0]}` },
    expect: 201,
    workspaceId: null,
  });
  made.workspaceId = workspace.id;
  const key = await call("/api-keys", { body: { name: `xss ${PAYLOADS[1]}` }, expect: 201 });
  workspaceKey = key.key;
  sdk = new Client({ apiUrl: `${authEndpoint}/langsmith`, apiKey: workspaceKey });

  // A trace whose every field holds the corpus, a child under it and a failed sibling turn.
  const startedAt = Date.now() - 60_000;
  const root = new RunTree({
    name: `xss-root ${PAYLOADS[2]}`,
    run_type: "chain",
    project_name: projectName,
    client: sdk,
    tracingEnabled: true,
    inputs: { question: corpus, [PAYLOADS[3]]: PAYLOADS[4] },
    start_time: startedAt,
    tags: PAYLOADS.slice(0, 4),
    extra: { metadata: { thread_id: threadId, note: corpus, [PAYLOADS[5]]: PAYLOADS[6] } },
  });
  await root.postRun();
  const child = root.createChild({
    name: `xss-child ${PAYLOADS[7]}`,
    run_type: "llm",
    inputs: { messages: [{ role: "user", content: corpus }] },
    start_time: startedAt + 1,
  });
  await child.postRun();
  await child.end(
    { choices: [{ message: { role: "assistant", content: corpus } }] },
    undefined,
    startedAt + 2,
  );
  await child.patchRun();
  await root.end({ answer: corpus }, undefined, startedAt + 150);
  await root.patchRun();
  const failed = new RunTree({
    name: `xss-failed ${PAYLOADS[8]}`,
    run_type: "tool",
    project_name: projectName,
    client: sdk,
    tracingEnabled: true,
    inputs: { url: PAYLOADS[3] },
    start_time: startedAt + 1000,
    extra: { metadata: { thread_id: threadId } },
  });
  await failed.postRun();
  await failed.end(undefined, corpus, startedAt + 1100);
  await failed.patchRun();
  await sdk.awaitPendingTraceBatches();
  made.rootId = root.id;
  const project = await until(async () => {
    const page = await call(`/projects?name_contains=${encodeURIComponent(projectName)}`);
    return page.items.find((item) => item.name === projectName);
  }, "the project is created");
  made.projectId = project.id;
  await until(
    async () => (await call(`/runs/${root.id}`).catch(() => null)) !== null,
    "the trace is readable",
  );

  await call("/feedback", {
    expect: 201,
    body: {
      run_id: root.id,
      key: "xss-note",
      score: 0.5,
      value: corpus,
      comment: corpus,
      correction: { text: corpus },
    },
  });

  made.dataset = await call("/datasets", {
    expect: 201,
    body: { name: `xss-data-${suffix} ${PAYLOADS[9]}`, description: corpus },
  });
  const examples = await call(`/datasets/${made.dataset.id}/examples`, {
    expect: 201,
    body: {
      examples: [
        { inputs: { question: corpus }, outputs: { answer: corpus }, metadata: { note: corpus } },
      ],
    },
  });
  made.exampleId = examples.example_ids[0];

  made.credential = await call("/provider-credentials", {
    expect: 201,
    body: {
      name: `xss-provider-${suffix} ${PAYLOADS[10]}`,
      base_url: provider.baseUrl,
      api_key: "not-a-real-key",
      default_model: "local-model",
    },
  });
  made.judge = await call("/evaluators", {
    expect: 201,
    body: {
      name: `xss_judge_${suffix}`,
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
      name: `xss-rule-${suffix} ${PAYLOADS[11]}`,
      evaluator_id: made.judge.id,
      target_kind: "project",
      project_id: made.projectId,
      enabled: false,
    },
  });
  made.experiment = await call("/experiments", {
    expect: 202,
    body: {
      name: `xss-experiment-${suffix} ${PAYLOADS[0]}`,
      dataset_id: made.dataset.id,
      evaluator_ids: [made.judge.id],
      target: {
        kind: "chat_completion",
        provider_credential_id: made.credential.id,
        model: "local-model",
        messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
      },
    },
  });
  await until(
    async () => (await call(`/experiments/${made.experiment.id}`)).progress?.state === "finished",
    "the experiment finishes",
    120_000,
  );
  made.judged = await until(
    async () => {
      const page = await call(`/feedback?project_id=${made.experiment.id}&limit=50`).catch(
        () => null,
      );
      return page?.items?.find((item) => item.comment?.includes(PAYLOADS[0]));
    },
    "the judge's comment holding the corpus is stored",
    60_000,
  ).catch(() => null);

  await call(`/feedback-configs/xss-note`, {
    method: "PUT",
    body: {
      config: {
        type: "categorical",
        categories: [
          { value: 0, label: PAYLOADS[1] },
          { value: 1, label: PAYLOADS[2] },
        ],
      },
    },
  });
  made.queue = await call("/annotation-queues", {
    expect: 201,
    body: {
      name: `xss-queue-${suffix} ${PAYLOADS[4]}`,
      description: corpus,
      rubric_instructions: corpus,
      rubric_items: [{ feedback_key: "xss-note", required: false }],
    },
  });
  await call(`/annotation-queues/${made.queue.id}/items`, {
    expect: 201,
    body: { run_ids: [root.id] },
  });
}

before(async () => {
  if (skip) {
    return;
  }
  provider = await startProvider();
  await seed();
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
  provider?.server.close();
});

const w = (path) => `${endpoint}/w/${made.workspaceId}${path}`;

/** Opens `path`, lets it settle, and returns what went wrong on it. */
async function visit(path, shown, meddle) {
  const context = await browser.newContext({ viewport: { width: 1360, height: 860 } });
  await context.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (event) => {
      console.error(
        `content security policy: ${event.effectiveDirective} blocked ${event.blockedURI}`,
      );
    });
  });
  const page = await context.newPage();
  const problems = [];
  page.on("dialog", async (dialog) => {
    problems.push(`a dialog opened: ${dialog.type()}`);
    await dialog.dismiss();
  });
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  page.on("console", (message) => {
    if (/content security policy|refused to/i.test(message.text())) {
      problems.push(`console: ${message.text()}`);
    }
  });
  page.on("request", (request) => {
    if (new URL(request.url()).origin !== endpoint) {
      problems.push(`request to another origin: ${request.url()}`);
    }
  });
  await page.goto(w(path));
  await page.waitForLoadState("networkidle");
  if (shown) {
    const deadline = Date.now() + 20_000;
    let text = "";
    while (Date.now() < deadline && !text.includes(shown)) {
      text = await page.evaluate(() => document.body.innerText);
      await page.waitForTimeout(100);
    }
    if (!text.includes(shown)) {
      problems.push(`the stored text is not shown; the page reads: ${text.slice(0, 600)}`);
    }
  }
  // Open every closed disclosure, so content behind one is rendered too.
  for (const toggle of await page.locator('[aria-expanded="false"]').all()) {
    await toggle.click({ timeout: 1000 }).catch(() => undefined);
  }
  if (meddle) {
    await meddle(page);
  }
  await page.waitForTimeout(300);
  const state = await page.evaluate(
    (selector) => ({
      ran: window.__xss ?? [],
      injected: [...document.querySelectorAll(selector)].map((element) =>
        element.outerHTML.slice(0, 120),
      ),
    }),
    INJECTED,
  );
  if (state.ran.length > 0) {
    problems.push(`payloads ran: ${state.ran.join(",")}`);
  }
  if (state.injected.length > 0) {
    problems.push(`injected elements: ${state.injected.join(" ")}`);
  }
  await context.close();
  return problems;
}

test("stored payloads are inert on every screen that shows them", { skip }, async () => {
  const img = "<img src=x onerror";
  const screens = [
    ["/projects", projectName],
    [`/p/${made.projectId}/traces`, "xss-root </script>"],
    [`/traces/${made.rootId}`, "xss-root </script>"],
    [`/p/${made.projectId}/threads`, img],
    [`/p/${made.projectId}/threads/${encodeURIComponent(threadId)}`, img],
    [`/p/${made.projectId}/feedback`, "xss-note"],
    [`/p/${made.projectId}/stats`, null],
    ["/datasets", "[link](javascript:"],
    [`/datasets/${made.dataset.id}`, "[link](javascript:"],
    [`/datasets/${made.dataset.id}/examples/${made.exampleId}`, img],
    ["/evaluators", made.judge.name],
    [`/evaluators/${made.judge.id}`, made.judge.name],
    ["/rules", "<meta http-equiv"],
    [`/rules/${made.rule.id}`, "<meta http-equiv"],
    ["/experiments", img],
    [`/experiments/${made.experiment.id}`, img],
    [`/experiments/compare?ids=${made.experiment.id}`, null],
    ["/queues", '<a href="javascript:'],
    [`/queues/${made.queue.id}`, '<a href="javascript:'],
    [`/queues/${made.queue.id}/review`, null],
    ["/settings/general", img],
    ["/settings/api-keys", '"><svg onload'],
    ["/settings/credentials", "<base href"],
    ["/settings/feedback-keys", "xss-note"],
  ];
  const failures = [];
  for (const [path, shown] of screens) {
    const problems = await visit(path, shown);
    if (problems.length > 0) {
      failures.push(`${path}: ${problems.join("; ")}`);
    }
  }
  assert.deepEqual(failures, []);
  assert.ok(made.judged, "the judge's comment with the corpus was stored and shown");

  // The guards are not blind: the same corpus written into a screen as markup is caught.
  const caught = await visit(`/p/${made.projectId}/traces`, null, (page) =>
    page.evaluate((html) => document.body.insertAdjacentHTML("beforeend", html), corpus),
  );
  assert.ok(
    caught.some((problem) => problem.startsWith("injected elements")),
    `the corpus as markup was not caught: ${caught.join("; ")}`,
  );
  assert.ok(provider.calls >= 2, "the target and the judge called the local provider");
});
