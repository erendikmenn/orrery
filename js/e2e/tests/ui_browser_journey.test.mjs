// The journey of one request in a real browser against a real orrery: the flow of an agent's
// trace, its playback, where it broke, what the reader says of the answer, and a model step
// changed and run again. scripts/ui-e2e.sh starts all of it and sets the variables; without
// them the tests are skipped. The tests work in a workspace of their own, and the model is a
// server local to the test, reached through a stored credential.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { after, before, test } from "node:test";

import { Client, RunTree } from "langsmith";
import { chromium } from "playwright-core";

const endpoint = process.env.ORRERY_UI_E2E_ENDPOINT;
const shots = process.env.ORRERY_UI_E2E_SHOTS;
const skip = endpoint ? false : "ORRERY_UI_E2E_ENDPOINT is not set; run `just ui-e2e`";

const suffix = randomUUID().slice(0, 8);
const projectName = `journey-${suffix}`;
const FIRST_ANSWER = "I do not know.";
const BETTER_ANSWER = "It rains in Izmir, says the forecast.";

const made = {};
let browser;
let provider;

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

async function call(path, body, workspaceId = made.workspaceId) {
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      "content-type": "application/json",
      ...(workspaceId ? { "x-workspace-id": workspaceId } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  assert.ok(response.ok, `${path}: ${response.status} ${text}`);
  return JSON.parse(text);
}

/** A model that answers well only when its system message asks for a source. */
async function startProvider() {
  const requests = [];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => {
      body += chunk;
    });
    request.on("end", () => {
      const asked = JSON.parse(body);
      requests.push(asked);
      const told = asked.messages.find((message) => message.role === "system")?.content ?? "";
      const known = asked.model === "local-model";
      response.writeHead(known ? 200 : 404, { "content-type": "application/json" });
      response.end(
        JSON.stringify(
          known
            ? {
                choices: [
                  {
                    index: 0,
                    finish_reason: "stop",
                    message: {
                      role: "assistant",
                      content: told.includes("source") ? BETTER_ANSWER : FIRST_ANSWER,
                    },
                  },
                ],
                usage: { prompt_tokens: 30, completion_tokens: 9, total_tokens: 39 },
              }
            : { error: { message: "no such model" } },
        ),
      );
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, requests, baseUrl: `http://127.0.0.1:${server.address().port}/v1` };
}

/** One step inside `parent`, from and to as milliseconds after `startedAt`. */
async function step(parent, startedAt, { name, type, from, to, inputs, outputs, error }) {
  const run = parent.createChild({
    name,
    run_type: type,
    inputs,
    start_time: startedAt + from,
  });
  await run.postRun();
  await run.end(outputs, error, startedAt + to);
  await run.patchRun();
}

/** An agent that asks its model, looks something up and asks its model again. */
async function sendAgent(client, name, toolError) {
  const startedAt = Date.now() - 60_000;
  const root = new RunTree({
    name,
    run_type: "chain",
    project_name: projectName,
    client,
    tracingEnabled: true,
    inputs: { question: "Does it rain in Izmir?" },
    start_time: startedAt,
  });
  await root.postRun();
  const system = { role: "system", content: "Answer in one sentence." };
  const user = { role: "user", content: "Does it rain in Izmir?" };
  const asks = {
    role: "assistant",
    content: "",
    tool_calls: [
      { id: "c1", type: "function", function: { name: "forecast", arguments: '{"city":"Izmir"}' } },
    ],
  };
  const tools = [
    {
      type: "function",
      function: { name: "forecast", parameters: { type: "object", properties: {} } },
    },
  ];
  await step(root, startedAt, {
    name: "model",
    type: "llm",
    from: 0,
    to: 400,
    inputs: { messages: [system, user], tools },
    outputs: asks,
  });
  await step(root, startedAt, {
    name: "forecast",
    type: "tool",
    from: 400,
    to: 900,
    inputs: { city: "Izmir" },
    ...(toolError ? { error: toolError } : { outputs: { output: "rain" } }),
  });
  if (!toolError) {
    await step(root, startedAt, {
      name: "model",
      type: "llm",
      from: 900,
      to: 1500,
      inputs: {
        messages: [system, user, asks, { role: "tool", tool_call_id: "c1", content: "rain" }],
        tools,
        temperature: 0,
      },
      outputs: { role: "assistant", content: FIRST_ANSWER },
    });
  }
  await root.end(toolError ? undefined : { answer: FIRST_ANSWER }, toolError, startedAt + 1500);
  await root.patchRun();
  return root;
}

before(async () => {
  if (skip) {
    return;
  }
  if (shots) {
    mkdirSync(shots, { recursive: true });
  }
  provider = await startProvider();
  made.workspaceId = (await call("/workspaces", { name: `journey ${suffix}` }, null)).id;
  const key = (await call("/api-keys", { name: "journey" })).key;
  const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: key });
  made.answered = await sendAgent(client, "weather-agent");
  made.failed = await sendAgent(client, "broken-agent", "ConnectionError: forecast is down");
  await client.awaitPendingTraceBatches();
  await call("/provider-credentials", {
    name: "local",
    base_url: provider.baseUrl,
    default_model: "local-model",
    api_key: "sk-journey-local-only",
  });
  for (const [root, count] of [
    [made.answered, 4],
    [made.failed, 3],
  ]) {
    await until(async () => {
      const trace = await call(`/traces/${root.trace_id}`);
      return trace.run_count === count && trace.runs.every((run) => run.status !== "pending");
    }, `the trace of ${root.name} is stored`);
  }
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
  provider?.server.close();
});

async function openTrace(root, { theme = "paper", viewport = { width: 1360, height: 860 } } = {}) {
  const context = await browser.newContext({ viewport });
  await context.addInitScript((chosen) => {
    window.localStorage.setItem("orrery.theme", chosen);
  }, theme);
  const page = await context.newPage();
  page.problems = [];
  page.on("pageerror", (error) => page.problems.push(error.message));
  await page.goto(`${endpoint}/w/${made.workspaceId}/traces/${root.trace_id}`);
  await page.getByRole("region", { name: "Flow", exact: true }).waitFor();
  return page;
}

async function closePage(page) {
  const { problems } = page;
  await page.context().close();
  assert.deepEqual(problems, []);
}

const shot = (page, name) =>
  shots ? page.screenshot({ path: join(shots, `${name}.png`) }) : undefined;
const flow = (page) => page.getByRole("region", { name: "Flow", exact: true });
const card = (page, name) => flow(page).getByRole("link", { name }).first();
const playback = (page) => page.getByRole("group", { name: "Playback" });
const panel = (page) => page.getByRole("complementary", { name: "Step detail" });
const press = (scope, name) => scope.getByRole("button", { name, exact: true }).click();
const moment = (page) =>
  playback(page).getByRole("slider", { name: "Moment" }).getAttribute("aria-valuetext");

/** Walks a trace by hand, then lets it play, and reads what the playback tells. */
async function playThrough(theme, viewport) {
  const page = await openTrace(made.answered, { theme, viewport });
  await card(page, /model/).waitFor();
  await card(page, /forecast/).waitFor();
  assert.equal(await moment(page), "The whole trace");

  const told = [];
  for (let index = 0; index < 8; index += 1) {
    await press(playback(page), "Next");
    told.push(await moment(page));
  }
  assert.deepEqual(
    told.map((text) => text.replace(/^[\d.]+ s: /, "")),
    [
      "weather-agent started",
      "model started",
      "model returned",
      "forecast started",
      "forecast returned",
      "model started",
      "model returned",
      "weather-agent returned",
    ],
  );
  await press(playback(page), "Back");
  await shot(page, `journey-playback-${theme}`);
  await press(playback(page), "Show all");
  assert.equal(await moment(page), "The whole trace");

  // Left alone, it reaches the end by itself.
  await press(playback(page), "Replay");
  await until(
    async () => (await moment(page)).endsWith("weather-agent returned"),
    "the replay ends",
  );
  const [scroll, client] = await page.evaluate(() => [
    document.documentElement.scrollWidth,
    document.documentElement.clientWidth,
  ]);
  assert.ok(scroll <= client, `the page scrolls sideways: ${scroll} over ${client}`);
  await closePage(page);
}

test("a request plays through its flow at 1360 px, in paper", { skip }, () =>
  playThrough("paper", { width: 1360, height: 860 }),
);

test("a request plays through its flow at 360 px, in night", { skip }, () =>
  playThrough("night", { width: 360, height: 780 }),
);

test("a failed request shows where it broke, and the playback goes there", { skip }, async () => {
  const page = await openTrace(made.failed);
  const detail = panel(page);
  await detail.getByRole("heading", { name: "forecast" }).waitFor();
  await detail.getByText("ConnectionError: forecast is down").first().waitFor();
  await press(playback(page), "Go to the failure");
  assert.match(await moment(page), /forecast failed$/);
  await shot(page, "journey-failure");
  await closePage(page);
});

test("a wrong answer is marked, its model step fixed, and the better one kept", { skip }, async () => {
  const page = await openTrace(made.answered);
  // The last call of the model is the one that gave the answer.
  await page
    .getByRole("treegrid")
    .getByRole("row", { name: /model/ })
    .last()
    .click();
  const detail = panel(page);
  await press(detail, "Edit and run again");
  const form = detail.getByRole("form", { name: "Edit and run again" });
  await form.getByText("The step's tool goes with it.").waitFor();

  // The name the agent used is not one this provider has.
  const calls = provider.requests.length;
  await form.getByLabel("Model").fill("gone-model");
  await press(form, "Run it");
  await form.getByText(/^The provider answered 404\./).waitFor();

  await form.getByLabel("Model").fill("local-model");
  await form.getByLabel("system").fill("Answer in one sentence, and name your source.");
  await press(form, "Run it again");
  const now = form.getByRole("region", { name: "Now" });
  await now.getByText(BETTER_ANSWER).waitFor();
  await form.getByRole("region", { name: "Before" }).getByText(FIRST_ANSWER).waitFor();
  assert.equal(provider.requests.length, calls + 2);
  const sent = provider.requests.at(-1);
  assert.equal(sent.temperature, 0);
  assert.equal(sent.tools[0].function.name, "forecast");
  assert.deepEqual(
    sent.messages.map((message) => message.role),
    ["system", "user", "assistant", "tool"],
  );
  assert.equal(sent.messages[3].tool_call_id, sent.messages[2].tool_calls[0].id);

  await press(form, "Keep as the answer I wanted");
  await form.getByText(/^Kept above/).waitFor();
  const verdict = detail.getByRole("region", { name: "Your verdict" });
  await verdict.getByText(BETTER_ANSWER).waitFor();
  await form.getByRole("region", { name: "Now" }).scrollIntoViewIfNeeded();
  await shot(page, "journey-rerun");

  // The trace is what the agent did: the new call is not in it.
  const trace = await call(`/traces/${made.answered.trace_id}`);
  assert.equal(trace.run_count, 4);
  const kept = await call(`/feedback?trace_id=${made.answered.trace_id}`);
  assert.deepEqual(
    kept.items.map(({ key, score, correction }) => ({ key, score, correction })),
    [{ key: "correctness", score: 0, correction: BETTER_ANSWER }],
  );
  await closePage(page);
});

test("an answer said not to be wanted is found again in the list", { skip }, async () => {
  const page = await openTrace(made.answered);
  // The answer is the root's, so the verdict that the list shows is given there.
  await page
    .getByRole("treegrid")
    .getByRole("row", { name: /weather-agent/ })
    .click();
  const verdict = panel(page).getByRole("region", { name: "Your verdict" });
  await verdict.getByText("Is this the answer you wanted?").waitFor();
  await verdict.locator('button:not([aria-disabled="true"])', { hasText: "No" }).click();
  await verdict.getByLabel("What did you want instead?").fill("Name the source.");
  await verdict.locator('button:not([aria-disabled="true"])', { hasText: "Save" }).click();
  await verdict.getByText("Name the source.").waitFor();

  await page.getByRole("link", { name: "All traces" }).click();
  const list = page.getByRole("table", { name: "Traces" });
  await list.getByRole("row", { name: /weather-agent/ }).getByText("not wanted").waitFor();
  await list.getByRole("row", { name: /broken-agent/ }).waitFor();
  await page.getByRole("button", { name: "Not wanted" }).click();
  await list.getByRole("row", { name: /broken-agent/ }).waitFor({ state: "detached" });
  assert.equal(await list.getByRole("row", { name: /weather-agent/ }).count(), 1);
  await shot(page, "journey-not-wanted");
  await closePage(page);
});
