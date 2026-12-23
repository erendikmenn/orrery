// Every screen built on the admin lane in a real browser against a real orrery: the sign-in,
// the traces list and the six settings tabs, with data made through the real API and SDK.
// scripts/ui-e2e.sh starts all of it and sets the variables; without them the tests are
// skipped. Each test works in a workspace of its own, so the order of the test files on the
// shared stack does not matter. No model is called: a provider here is local to the test, and
// a job ends through the worker API.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { after, before, test } from "node:test";

import { Client, RunTree } from "langsmith";
import { chromium } from "playwright-core";

const endpoint = process.env.ORRERY_UI_E2E_ENDPOINT;
const authEndpoint = process.env.ORRERY_UI_E2E_AUTH_ENDPOINT;
const shots = process.env.ORRERY_UI_E2E_SHOTS;
const skip = endpoint ? false : "ORRERY_UI_E2E_ENDPOINT is not set; run `just ui-e2e`";

/** Read where it is used, so no local holds it long. */
const workerToken = () => process.env.ORRERY_UI_E2E_WORKER_TOKEN;

const suffix = randomUUID().slice(0, 8);
const workerId = `ui-admin-${suffix}`;

const VIEWS = {
  desktop: { width: 1360, height: 860 },
  phone: { width: 360, height: 740 },
};
const THEMES = {
  paper: { colorScheme: "light", background: "rgb(243, 248, 253)" },
  night: { colorScheme: "dark", background: "rgb(16, 28, 41)" },
};

let browser;
/** What the sweep of the screens reads: one workspace holding a row of everything. */
let seeded;

async function until(check, what, timeoutMs = 20_000) {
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

/** One call of the API, which must answer `expect`. */
async function call(path, { method, workspaceId, body, expect = 200, base = endpoint, key } = {}) {
  const headers = { accept: "application/json" };
  if (workspaceId) {
    headers["x-workspace-id"] = workspaceId;
  }
  if (key) {
    headers["x-api-key"] = key;
  }
  if (body !== undefined) {
    headers["content-type"] = "application/json";
  }
  const response = await fetch(`${base}/api/v1${path}`, {
    method: method ?? (body === undefined ? "GET" : "POST"),
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  assert.equal(response.status, expect, `${path}: ${text}`);
  return text === "" ? undefined : JSON.parse(text);
}

async function newWorkspace(label) {
  const created = await call("/workspaces", {
    body: { name: `admin-${label}-${suffix}` },
    expect: 201,
  });
  return created.id;
}

async function storeCredential(workspaceId, name, baseUrl = "https://api.openai.invalid/v1") {
  return call("/provider-credentials", {
    workspaceId,
    expect: 201,
    body: {
      name,
      provider: "openai_compatible",
      base_url: baseUrl,
      api_key: `sk-fake-${suffix}`,
      default_model: "test-model",
    },
  });
}

/** A job the server queues and no worker takes until a test leases it. */
const startJob = (workspaceId, credentialId) =>
  call(`/provider-credentials/${credentialId}/test`, {
    workspaceId,
    expect: 202,
    body: { through_worker: true, max_tokens: 1 },
  });

async function asWorker(path, body) {
  const response = await fetch(`${endpoint}/api/v1/worker/jobs${path}`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Bearer ${workerToken()}` },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
  const text = await response.text();
  assert.equal(response.status, 200, `${path}: ${text}`);
  return JSON.parse(text);
}

/** Leases the job named. A job left queued by another test waits out its short lease. */
const lease = (jobId) =>
  until(async () => {
    const { jobs } = await asWorker("/lease", {
      worker_id: workerId,
      kinds: ["credential_check"],
      max_jobs: 32,
      wait_seconds: 0,
      lease_seconds: 60,
    });
    return jobs.find((job) => job.id === jobId);
  }, `job ${jobId} is leased`);

/** The body as text, so a test can send a number JSON.stringify would round. */
const complete = (job, result = '{"ok":true,"model":"test-model","latency_ms":12}') =>
  asWorker(
    `/${job.id}/complete`,
    `{"worker_id":${JSON.stringify(workerId)},"attempt":${job.attempts},"result":${result}}`,
  );

const fail = (job, error) =>
  asWorker(`/${job.id}/fail`, { worker_id: workerId, attempt: job.attempts, error, retryable: false });

async function sendTrace(client, project, name, { error, open, input } = {}) {
  const startedAt = Date.now() - 5000;
  const run = new RunTree({
    name,
    run_type: "llm",
    project_name: project,
    client,
    tracingEnabled: true,
    inputs: { question: input ?? name },
    start_time: startedAt,
  });
  await run.postRun();
  if (!open) {
    const usage = { input_tokens: 5, output_tokens: 2, total_tokens: 7 };
    await run.end({ answer: "done", usage_metadata: usage }, error, startedAt + 250);
    await run.patchRun();
  }
}

/** One row of everything, sent the way a user's own code and Settings would send it. */
async function seed() {
  const workspaceId = await newWorkspace("sweep");
  const madeKey = await call("/api-keys", {
    workspaceId,
    expect: 201,
    body: { name: `seed-key-${suffix}` },
  });
  const project = `admin-project-${suffix}`;
  const sdk = new Client({ apiUrl: `${authEndpoint}/langsmith`, apiKey: madeKey.key });
  await sendTrace(sdk, project, "fine-trace", { input: `the word ${suffix}` });
  await sendTrace(sdk, project, "broken-trace", { error: "deliberate failure" });
  await sendTrace(sdk, project, "open-trace", { open: true });
  await sdk.awaitPendingTraceBatches();
  const found = await until(async () => {
    const page = await call(`/projects?name_contains=${project}`, { workspaceId });
    return page.items.find((item) => item.name === project);
  }, "the project is created");
  await until(async () => {
    const to = new Date(Date.now() + 60_000).toISOString();
    const from = new Date(Date.now() - 3_600_000).toISOString();
    const page = await call("/runs/query", {
      workspaceId,
      body: { project_ids: [found.id], time_range: { from, to }, root_only: true, limit: 100 },
    });
    return page.items.length === 3;
  }, "the traces can be read");

  const credential = await storeCredential(workspaceId, `seed-credential-${suffix}`);
  await call(`/feedback-configs/seed-quality-${suffix}`, {
    method: "PUT",
    workspaceId,
    body: { config: { type: "continuous", min: 0, max: 1 } },
  });
  await call("/model-prices", {
    workspaceId,
    expect: 201,
    body: {
      model_pattern: `^seed-${suffix}$`,
      input_usd_per_million: 1.5,
      output_usd_per_million: 2,
    },
  });
  const job = await startJob(workspaceId, credential.id);
  return { workspaceId, projectId: found.id, jobId: job.id, keyName: `seed-key-${suffix}` };
}

before(async () => {
  if (skip) {
    return;
  }
  if (shots) {
    mkdirSync(shots, { recursive: true });
  }
  seeded = await seed();
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
});

/** A fresh page, with everything it did wrong gathered for `closePage`. */
async function openPage(origin, options = {}) {
  const context = await browser.newContext({
    viewport: VIEWS.desktop,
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
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: join(shots, `${name}.png`) });
  }
}

async function assertNoSidewaysScroll(page, where) {
  const widths = await page.evaluate(() => ({
    page: document.documentElement.scrollWidth,
    window: window.innerWidth,
  }));
  assert.equal(widths.page, widths.window, `${where}: the page scrolls sideways`);
}

/** That the next stop after the heading takes the ring of docs/ui.md section 2.6. */
async function assertRingAfterHeading(page, where) {
  await page.locator("h1").first().focus();
  await page.keyboard.press("Tab");
  const seen = await page.evaluate(() => {
    const element = document.activeElement;
    if (!element || element === document.body) {
      return null;
    }
    const style = getComputedStyle(element);
    return { tag: element.tagName, outline: `${style.outlineStyle} ${style.outlineWidth}` };
  });
  if (seen) {
    assert.equal(seen.outline, "solid 2px", `${where}: no ring on ${seen.tag}`);
  }
}

/** Touch targets of docs/ui.md section 2.6, for the buttons a page shows on a phone. */
async function assertTouchTargets(page, where) {
  const small = await page.locator("main button:visible").evaluateAll((buttons) =>
    buttons
      .map((button) => ({
        name: button.getAttribute("aria-label") ?? button.textContent?.trim(),
        width: Math.round(button.getBoundingClientRect().width),
        height: Math.round(button.getBoundingClientRect().height),
      }))
      .filter((box) => box.width < 44 || box.height < 44),
  );
  assert.deepEqual(small, [], `${where}: buttons under 44 px`);
}

const settings = (workspaceId, path) => `/w/${workspaceId}/settings/${path}`;
const rowOf = (page, table, text) =>
  page.getByRole("table", { name: table }).getByRole("row").filter({ hasText: text });
const count = (page) => page.locator("main output").first();

/** Waits for a list's count, and says what it read when it never came. */
async function countSays(page, wanted, what) {
  let said = "";
  try {
    await until(async () => {
      said = await count(page).textContent();
      return wanted.test(said);
    }, what);
  } catch {
    assert.fail(`${what}: the count says "${said}"`);
  }
}

/**
 * One screen in both themes, on a desktop and on a phone. The theme comes from the system's
 * colour scheme, so it also covers the default choice.
 */
async function sweep(name, path, ready, origin = endpoint) {
  for (const [viewName, viewport] of Object.entries(VIEWS)) {
    for (const [themeName, theme] of Object.entries(THEMES)) {
      const where = `${name}, ${themeName}, ${viewName}`;
      const page = await openPage(origin, { viewport, colorScheme: theme.colorScheme });
      await page.goto(`${origin}${path()}`);
      await ready(page);
      const surface = await page.evaluate(() => ({
        theme: document.documentElement.dataset.theme,
        background: getComputedStyle(document.body).backgroundColor,
      }));
      assert.deepEqual(surface, { theme: themeName, background: theme.background }, where);
      await assertNoSidewaysScroll(page, where);
      if (viewName === "phone") {
        await assertTouchTargets(page, where);
      }
      await shot(page, `${name}-${themeName}-${viewName}`);
      await assertRingAfterHeading(page, where);
      await closePage(page);
    }
  }
}

test("the sign-in screen holds in both themes and on a phone", { skip }, async () => {
  await sweep(
    "sign-in",
    () => "/sign-in",
    (page) => page.getByLabel("API key").waitFor(),
    authEndpoint,
  );
});

test("the traces list shows its rows in both themes and on a phone", { skip }, async () => {
  await sweep(
    "traces",
    () => `/w/${seeded.workspaceId}/p/${seeded.projectId}/traces`,
    (page) => rowOf(page, "Traces", "fine-trace").waitFor(),
  );
});

test("General shows the workspace in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-general",
    () => settings(seeded.workspaceId, "general"),
    async (page) => {
      await page.getByRole("table", { name: "Workspaces" }).waitFor();
      assert.equal(
        await page.getByLabel("Workspace name", { exact: true }).inputValue(),
        `admin-sweep-${suffix}`,
      );
    },
  );
});

test("API keys shows its row in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-api-keys",
    () => settings(seeded.workspaceId, "api-keys"),
    (page) => rowOf(page, "API keys", seeded.keyName).waitFor(),
  );
});

test("Provider credentials shows its row in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-credentials",
    () => settings(seeded.workspaceId, "credentials"),
    (page) => rowOf(page, "Provider credentials", `seed-credential-${suffix}`).waitFor(),
  );
});

test("Feedback keys shows its row in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-feedback-keys",
    () => settings(seeded.workspaceId, "feedback-keys"),
    (page) => rowOf(page, "Feedback keys", `seed-quality-${suffix}`).waitFor(),
  );
});

test("Model prices shows its row in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-prices",
    () => settings(seeded.workspaceId, "prices"),
    (page) => rowOf(page, "Model prices", `seed-${suffix}`).waitFor(),
  );
});

test("Jobs shows its row in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-jobs",
    () => settings(seeded.workspaceId, "jobs"),
    (page) => rowOf(page, "Jobs", seeded.jobId).waitFor(),
  );
});

test("the page of one job holds in both themes and on a phone", { skip }, async () => {
  await sweep(
    "settings-job",
    () => settings(seeded.workspaceId, `jobs/${seeded.jobId}`),
    (page) => page.getByRole("group", { name: "Payload" }).waitFor(),
  );
});

test("the datasets screen is built and reads inside the frame", { skip }, async () => {
  await sweep(
    "datasets",
    () => `/w/${seeded.workspaceId}/datasets`,
    async (page) => {
      await page.getByRole("heading", { name: "Datasets", exact: true }).waitFor();
      assert.ok((await page.getByRole("button", { name: "Create dataset" }).count()) > 0);
    },
  );
});

test("an address that is nothing says so and links home", { skip }, async () => {
  await sweep(
    "not-found",
    () => "/no/such/address",
    (page) => page.getByRole("link", { name: "Go to your workspace" }).waitFor(),
  );
});

test("a workspace with nothing in it says what is missing on each tab", { skip }, async () => {
  const workspaceId = await newWorkspace("empty");
  const screens = [
    ["api-keys", "No API keys yet"],
    ["credentials", "No provider credentials yet"],
    ["feedback-keys", "No feedback keys yet"],
    ["jobs", "No jobs yet"],
  ];
  for (const [tab, words] of screens) {
    for (const [themeName, theme] of Object.entries(THEMES)) {
      const page = await openPage(endpoint, {
        viewport: VIEWS.phone,
        colorScheme: theme.colorScheme,
      });
      await page.goto(`${endpoint}${settings(workspaceId, tab)}`);
      await page.getByText(words).waitFor();
      await assertNoSidewaysScroll(page, `${tab}, empty, ${themeName}`);
      await shot(page, `settings-${tab}-empty-${themeName}-phone`);
      await closePage(page);
    }
  }
});

test("a project with no runs says how to send the first", { skip }, async () => {
  const workspaceId = await newWorkspace("no-runs");
  const project = await call("/projects", {
    workspaceId,
    expect: 201,
    body: { name: `empty-project-${suffix}` },
  });
  for (const [themeName, theme] of Object.entries(THEMES)) {
    const page = await openPage(endpoint, {
      viewport: VIEWS.phone,
      colorScheme: theme.colorScheme,
    });
    await page.goto(`${endpoint}/w/${workspaceId}/p/${project.id}/traces`);
    await page.getByText("No traces yet").waitFor();
    await assertNoSidewaysScroll(page, `no traces, ${themeName}`);
    await shot(page, `traces-empty-${themeName}-phone`);
    await closePage(page);
  }
});

test("signing in goes by keyboard, refuses a bad key, and Sign out ends it", { skip }, async () => {
  const workspaceId = await newWorkspace("sign-in");
  const made = await call("/api-keys", {
    workspaceId,
    expect: 201,
    body: { name: `sign-in-${suffix}` },
  });
  const page = await openPage(authEndpoint, {
    viewport: VIEWS.phone,
    colorScheme: "dark",
  });
  await page.goto(`${authEndpoint}${settings(workspaceId, "general")}`);
  const field = page.getByLabel("API key");
  await field.waitFor();
  assert.match(page.url(), /\/sign-in/);

  await field.focus();
  await page.keyboard.type("orr_not_a_real_key");
  await page.keyboard.press("Enter");
  await page.getByText("That key was refused.").waitFor();
  assert.equal(await field.getAttribute("aria-describedby"), "sign-in-error");
  await shot(page, "sign-in-refused-night-phone");

  await field.fill(made.key);
  await page.keyboard.press("Enter");
  await page.getByLabel("Workspace name", { exact: true }).waitFor();
  assert.equal(new URL(page.url()).pathname, settings(workspaceId, "general"));
  assert.equal(await page.getByLabel("New workspace name").count(), 0);
  assert.ok(!page.url().includes(made.key));

  await page.getByRole("button", { name: "Sign out" }).click();
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.length), 0);
  await closePage(page);
});

test("the traces list finds, filters and opens a trace on a phone", { skip }, async () => {
  const page = await openPage(endpoint, { viewport: VIEWS.phone, colorScheme: "dark" });
  await page.goto(`${endpoint}/w/${seeded.workspaceId}/p/${seeded.projectId}/traces`);
  await rowOf(page, "Traces", "fine-trace").waitFor();
  assert.match(await rowOf(page, "Traces", "broken-trace").textContent(), /error/);
  assert.match(await rowOf(page, "Traces", "open-trace").textContent(), /running/);

  await page.getByRole("searchbox", { name: "Search traces" }).fill(suffix);
  await until(
    async () => (await page.getByRole("table", { name: "Traces" }).getByRole("link").count()) === 1,
    "the search keeps one trace",
  );
  await page.getByRole("searchbox", { name: "Search traces" }).fill("");
  await rowOf(page, "Traces", "broken-trace").waitFor();

  await page.getByRole("button", { name: "Errors only" }).click();
  await until(async () => (await rowOf(page, "Traces", "fine-trace").count()) === 0, "errors only");
  await assertNoSidewaysScroll(page, "Errors only on a phone");

  await rowOf(page, "Traces", "broken-trace").getByRole("link").click();
  await page.getByRole("heading", { name: "Trace", level: 1 }).waitFor();
  await page.goBack();
  await rowOf(page, "Traces", "broken-trace").waitFor();
  assert.match(page.url(), /error/);
  await closePage(page);
});

test("General renames, lists, switches and keeps the theme across the tabs", { skip }, async () => {
  const workspaceId = await newWorkspace("general");
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "general")}`);
  const field = page.getByLabel("Workspace name", { exact: true });
  await field.waitFor();

  const renamed = `renamed-${suffix}`;
  await field.fill(renamed);
  await page.getByRole("button", { name: "Save name" }).click();
  await page.getByText("Name saved.").waitFor();
  const table = page.getByRole("table", { name: "Workspaces" });
  await table.getByRole("link", { name: renamed }).waitFor();
  await until(
    async () => (await call(`/workspaces/${workspaceId}`)).name === renamed,
    "the server holds the new name",
  );

  const theme = () => page.evaluate(() => document.documentElement.dataset.theme);
  await page.getByRole("button", { name: "Night" }).click();
  assert.equal(await theme(), "night");
  await page.getByRole("navigation", { name: "Settings sections" }).getByText("Jobs").click();
  await page.getByText("No jobs yet").waitFor();
  assert.equal(await theme(), "night");
  await page.reload();
  await page.getByText("No jobs yet").waitFor();
  assert.equal(await theme(), "night");
  await page.getByRole("navigation", { name: "Settings sections" }).getByText("General").click();
  await page.getByRole("button", { name: "Night", pressed: true }).waitFor();
  await page.getByRole("button", { name: "Light" }).click();
  assert.equal(await theme(), "paper");
  await closePage(page);
});

test("a key made in API keys works, shows its expiry and ends when revoked", { skip }, async () => {
  const workspaceId = await newWorkspace("keys");
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "api-keys")}`);
  await page.getByText("No API keys yet").waitFor();

  const name = `made-${suffix}`;
  const expiry = new Date(Date.now() + 3 * 86_400_000).toISOString().slice(0, 10);
  await page.getByLabel("Key name").fill(name);
  await page.getByLabel("Expires on (UTC, optional)").fill(expiry);
  await page.getByRole("button", { name: "Create key" }).click();
  const dialog = page.getByRole("dialog", { name: "Your new API key" });
  await dialog.waitFor();
  const made = await dialog.getByRole("textbox").inputValue();
  await shot(page, "settings-api-keys-shown-once-paper-desktop");
  await dialog.getByRole("button", { name: "Done" }).click();
  await dialog.waitFor({ state: "detached" });
  await until(async () => !(await page.content()).includes(made), "the key leaves the page");

  const row = rowOf(page, "API keys", name);
  await row.waitFor();
  assert.match(await row.textContent(), new RegExp(expiry));
  await call("/workspaces", { base: authEndpoint, key: made });

  await page.getByRole("button", { name: `Revoke ${name}` }).click();
  const confirm = page.getByRole("dialog", { name: "Revoke this key?" });
  await confirm.getByRole("button", { name: "Revoke key" }).click();
  await confirm.waitFor({ state: "detached" });
  await rowOf(page, "Revoked API keys", name).waitFor();
  await until(
    async () => {
      await call("/workspaces", { base: authEndpoint, key: made, expect: 401 });
      return true;
    },
    "the revoked key is refused",
  );
  await shot(page, "settings-api-keys-revoked-paper-desktop");
  await closePage(page);
});

/** An OpenAI-compatible provider local to the test: nothing leaves this machine. */
async function localProvider() {
  const calls = [];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => {
      body += chunk;
    });
    request.on("end", () => {
      calls.push(JSON.parse(body || "{}"));
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: "chatcmpl-local",
          object: "chat.completion",
          choices: [
            { index: 0, finish_reason: "stop", message: { role: "assistant", content: "OK" } },
          ],
          usage: { prompt_tokens: 7, completion_tokens: 1, total_tokens: 8 },
        }),
      );
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
    calls,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

test("a credential is added, tested directly and through a worker, then deleted", { skip }, async (t) => {
  const provider = await localProvider();
  t.after(() => provider.close());
  const workspaceId = await newWorkspace("credentials");
  const name = `local-${suffix}`;
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "credentials")}`);
  await page.getByText("No provider credentials yet").waitFor();

  await page.getByRole("button", { name: "New credential" }).click();
  const form = page.getByRole("dialog", { name: "New provider credential" });
  await form.getByLabel("Name", { exact: true }).fill(name);
  await form.getByLabel(/^Base URL/).fill(provider.baseUrl);
  await form.getByLabel("API key", { exact: true }).fill(`sk-fake-ui-${suffix}`);
  await form.getByLabel("Default model (optional)").fill("test-model");
  await form.getByRole("button", { name: "Save credential" }).click();
  await page.getByText(`Credential ${name} added.`).waitFor();
  const stored = (await call("/provider-credentials", { workspaceId })).items[0];

  await page.getByRole("button", { name: `Test ${name}` }).click();
  const tester = page.getByRole("dialog", { name: `Test ${name}` });
  const send = tester.getByRole("button", { name: "Send test call (spends money)" });
  await send.click();
  await tester.getByText("The test call worked.").waitFor();
  assert.equal(provider.calls.length, 1);

  // Through a worker: the dialog follows the job while this test plays the worker.
  const newestJob = async () => (await call("/jobs", { workspaceId })).items[0];
  await tester.getByRole("button", { name: "Through worker" }).click();
  await send.click();
  await tester.getByText(/^Queued\. A worker must be running/).waitFor();
  const first = await lease((await until(newestJob, "the job exists")).id);
  await tester.getByText("A worker has this job.").waitFor();
  await complete(first);
  await tester.getByText("The test call worked, through a worker.").waitFor();
  await shot(page, "settings-credentials-through-worker-paper-desktop");

  const earlier = first.id;
  await send.click();
  const second = await until(async () => {
    const job = await newestJob();
    return job.id !== earlier && job;
  }, "a second job exists");
  await fail(await lease(second.id), "the provider said no");
  const refused = tester.getByRole("alert");
  await refused.getByText("The test failed.").waitFor();
  assert.match(await refused.textContent(), /the provider said no/);
  assert.equal(provider.calls.length, 1, "a worker's job is the worker's to call");
  await tester.getByRole("button", { name: "Close" }).click();
  await tester.waitFor({ state: "detached" });

  await page.getByRole("button", { name: `Delete ${name}` }).click();
  const confirm = page.getByRole("dialog", { name: "Delete this credential?" });
  await confirm.getByRole("button", { name: "Delete credential" }).click();
  await page.getByText(`Credential ${name} deleted.`).waitFor();
  await page.getByText("No provider credentials yet").waitFor();
  await closePage(page);
});

test("Feedback keys takes each type, refuses a repeat and says when a rubric holds one", { skip }, async () => {
  const workspaceId = await newWorkspace("feedback");
  const held = `held-${suffix}`;
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "feedback-keys")}`);
  await page.getByText("No feedback keys yet").waitFor();

  const form = page.getByRole("dialog", { name: "New feedback key" });
  const open = () => page.getByRole("button", { name: "New feedback key" }).click();
  const save = () => form.getByRole("button", { name: "Save key" }).click();

  await open();
  await form.getByLabel("Key", { exact: true }).fill(held);
  await form.getByLabel("Lowest score (optional)").fill("0");
  await form.getByLabel("Highest score (optional)").fill("5");
  await save();
  await page.getByText(`Key ${held} added.`).waitFor();
  await rowOf(page, "Feedback keys", held).getByText("0 to 5").waitFor();

  await open();
  await form.getByLabel("Key", { exact: true }).fill(`kind-${suffix}`);
  await form.getByLabel("Type").selectOption("categorical");
  await form.getByRole("button", { name: "Add row" }).click();
  await form.getByRole("button", { name: "Add row" }).click();
  await form.getByLabel("Row 1 value").fill("1");
  await form.getByLabel("Row 1 label (optional)").fill("good");
  await form.getByLabel("Row 2 value").fill("0");
  await form.getByLabel("Row 2 label (optional)").fill("bad");
  await save();
  await rowOf(page, "Feedback keys", `kind-${suffix}`).getByText("2 categories").waitFor();

  await open();
  await form.getByLabel("Key", { exact: true }).fill(`note-${suffix}`);
  await form.getByLabel("Type").selectOption("freeform");
  await save();
  await rowOf(page, "Feedback keys", `note-${suffix}`).waitFor();

  // A key that has a config is refused here, since a PUT would replace it.
  await open();
  await form.getByLabel("Key", { exact: true }).fill(held);
  await save();
  await form.getByText(`The key ${held} already has a config.`, { exact: false }).waitFor();
  await page.keyboard.press("Escape");
  await form.waitFor({ state: "detached" });

  await call("/annotation-queues", {
    workspaceId,
    expect: 201,
    body: { name: `queue-${suffix}`, rubric_items: [{ feedback_key: held }] },
  });
  await page.getByRole("button", { name: `Delete ${held}` }).click();
  const confirm = page.getByRole("dialog", { name: "Delete this key?" });
  await confirm.getByRole("button", { name: "Delete key" }).click();
  const refusal = confirm.getByRole("alert");
  await refusal.waitFor();
  assert.match(await refusal.textContent(), /rubric/);
  await shot(page, "settings-feedback-keys-in-use-paper-desktop");
  await confirm.getByRole("button", { name: "Cancel" }).click();
  await confirm.waitFor({ state: "detached" });
  await rowOf(page, "Feedback keys", held).waitFor();
  await closePage(page);
});

test("Model prices reads the next page, shows a whole row and stops at 500", { skip }, async () => {
  const workspaceId = await newWorkspace("prices");
  const price = (index) => ({
    model_pattern: `^bulk-${String(index).padStart(3, "0")}-${suffix}$`,
    input_usd_per_million: 0.25,
    output_usd_per_million: 1.25,
  });
  for (let index = 0; index < 60; index += 1) {
    await call("/model-prices", { workspaceId, expect: 201, body: price(index) });
  }

  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "prices")}`);
  const table = page.getByRole("table", { name: "Model prices" });
  await table.waitFor();
  await countSays(page, /^50 prices loaded$/, "a first page");
  const scroller = table.locator("xpath=..");
  await scroller.evaluate((element) => element.scrollTo(0, element.scrollHeight));
  await until(async () => {
    await scroller.evaluate((element) => element.scrollTo(0, element.scrollHeight));
    return !/^50 /.test(await count(page).textContent());
  }, "the second page arrives");
  await countSays(page, /^(?:[6-9]\d|\d{3,}) prices/, "more than the first page");

  await scroller.evaluate((element) => element.scrollTo(0, 0));
  const pattern = price(59).model_pattern;
  await page.getByRole("button", { name: `View ${pattern}` }).click();
  const view = page.getByRole("dialog", { name: "Model price" });
  await view.waitFor();
  assert.match(await view.textContent(), new RegExp(`bulk-059-${suffix}`));
  assert.match(await view.textContent(), /\$0\.25/);
  await shot(page, "settings-prices-view-paper-desktop");
  await view.getByRole("button", { name: "Close" }).click();
  await view.waitFor({ state: "detached" });

  for (let index = 60; index < 500; index += 1) {
    await call("/model-prices", { workspaceId, expect: 201, body: price(index) });
  }
  await page.getByRole("button", { name: "New price" }).click();
  const form = page.getByRole("dialog", { name: "New model price" });
  await form.getByLabel("Model pattern").fill(`^past-the-cap-${suffix}$`);
  await form.getByLabel("Input, USD per million tokens").fill("1");
  await form.getByLabel("Output, USD per million tokens").fill("1");
  await form.getByRole("button", { name: "Add price" }).click();
  await form.getByText(/already has its 500 price rows/).waitFor();
  await shot(page, "settings-prices-cap-paper-desktop");
  await closePage(page);
});

test("Jobs shows each state, follows a job as it ends, and filters", { skip }, async () => {
  const workspaceId = await newWorkspace("jobs");
  const credential = await storeCredential(workspaceId, `jobs-${suffix}`);
  const start = () => startJob(workspaceId, credential.id);

  const succeeded = await lease((await start()).id);
  await complete(succeeded);
  const failed = await lease((await start()).id);
  await fail(failed, "the provider said no");
  const cancelled = await start();
  await call(`/jobs/${cancelled.id}/cancel`, { workspaceId, method: "POST" });
  const leased = await lease((await start()).id);
  const queued = await start();

  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "jobs")}`);
  const statuses = {
    succeeded: succeeded.id,
    failed: failed.id,
    cancelled: cancelled.id,
    leased: leased.id,
    queued: queued.id,
  };
  for (const [status, id] of Object.entries(statuses)) {
    await until(
      async () => (await rowOf(page, "Jobs", id).textContent()).includes(status),
      `the row of ${id} says ${status}`,
    );
  }
  await page.getByText(/Queued jobs wait for a worker/).waitFor();
  await shot(page, "settings-jobs-every-state-paper-desktop");

  // The page polls while a job on it is live, so the end of this one comes by itself.
  await complete(leased);
  await until(
    async () => (await rowOf(page, "Jobs", leased.id).textContent()).includes("succeeded"),
    "the leased job ends without a reload",
  );

  await page.getByLabel("Status").selectOption("failed");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await until(
    async () => (await page.getByRole("table", { name: "Jobs" }).getByRole("link").count()) === 1,
    "the filter keeps the failed job",
  );
  assert.match(page.url(), /status=failed/);
  await page.getByRole("button", { name: "Clear filters" }).click();
  await rowOf(page, "Jobs", queued.id).waitFor();
  await closePage(page);
});

test("the page of one job shows a failure, a result and a retry", { skip }, async () => {
  const workspaceId = await newWorkspace("job-page");
  const credential = await storeCredential(workspaceId, `job-page-${suffix}`);
  const longError = `no${"x".repeat(2000)}`;
  const failed = await lease((await startJob(workspaceId, credential.id)).id);
  await fail(failed, longError);
  const exact = "9007199254740993";
  const done = await lease((await startJob(workspaceId, credential.id)).id);
  await complete(done, `{"ok":true,"model":"test-model","latency_ms":${exact}}`);

  const page = await openPage(endpoint, { viewport: VIEWS.phone, colorScheme: "dark" });
  await page.goto(`${endpoint}${settings(workspaceId, `jobs/${failed.id}`)}`);
  const error = page.getByRole("region", { name: "Last error" }).getByRole("alert");
  await error.waitFor();
  assert.equal((await error.textContent()).trim(), longError);
  const colours = await error.evaluate((element) => ({
    text: getComputedStyle(element).color,
    accent: (() => {
      const probe = document.createElement("span");
      probe.style.color = "var(--accent)";
      document.body.append(probe);
      const value = getComputedStyle(probe).color;
      probe.remove();
      return value;
    })(),
  }));
  assert.equal(colours.text, colours.accent, "a failure reads in accent");
  await assertNoSidewaysScroll(page, "a long error on a phone");
  await shot(page, "settings-job-failed-night-phone");

  await page.getByRole("button", { name: "Retry job" }).click();
  const confirm = page.getByRole("dialog", { name: "Retry this job?" });
  await confirm.getByRole("button", { name: "Retry job" }).click();
  await confirm.waitFor({ state: "detached" });
  await page.getByText("Queued. A worker must be running to take this job.").waitFor();

  await page.goto(`${endpoint}${settings(workspaceId, `jobs/${done.id}`)}`);
  const result = page.getByRole("group", { name: "Result" });
  await result.waitFor();
  assert.match(await result.textContent(), new RegExp(exact), "a large number stays exact");
  await assertNoSidewaysScroll(page, "a result on a phone");
  await shot(page, "settings-job-succeeded-night-phone");
  await closePage(page);
});

test("a long jobs list reads its next page as it scrolls", { skip }, async () => {
  const workspaceId = await newWorkspace("jobs-paged");
  const credential = await storeCredential(workspaceId, `paged-${suffix}`);
  for (let index = 0; index < 55; index += 1) {
    await startJob(workspaceId, credential.id);
  }
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settings(workspaceId, "jobs")}`);
  const table = page.getByRole("table", { name: "Jobs" });
  await table.waitFor();
  await countSays(page, /^50 jobs loaded$/, "a first page");
  const scroller = table.locator("xpath=..");
  await until(async () => {
    await scroller.evaluate((element) => element.scrollTo(0, element.scrollHeight));
    return (await count(page).textContent()) === "55 jobs";
  }, "the second page arrives");
  await closePage(page);
});
