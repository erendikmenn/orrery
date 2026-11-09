// The UI in a real browser against a real orrery: the release binary, its embedded
// assets, real stores and runs sent through the LangSmith SDK. scripts/ui-e2e.sh starts
// all of it and sets the variables; without them the tests are skipped.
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

/** The API key of the second workspace, read where it is used so no local holds it long. */
const apiKey = () => process.env.ORRERY_UI_E2E_API_KEY;

const PAGE_SIZE = 50;
const OK_TRACES = 58;
const FAILED_TRACES = 3;
const ALL_TRACES = OK_TRACES + FAILED_TRACES + 2; // and the open one and the needle

const CONTENT_SECURITY_POLICY =
  "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; " +
  "font-src 'self'; connect-src 'self'; worker-src 'self'; base-uri 'none'; " +
  "form-action 'none'; frame-ancestors 'none'";

const suffix = randomUUID().slice(0, 8);
const mainProject = `ui-main-${suffix}`;
const otherProject = `ui-other-${suffix}`;
const secondProject = `ui-second-${suffix}`;
const needle = `needle${suffix}`;
const childWord = `child${suffix}`;

let browser;
let workspaces;
let mainProjectId;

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

async function api(base, path, { key, workspaceId, body } = {}) {
  const headers = { accept: "application/json" };
  if (key) {
    headers["x-api-key"] = key;
  }
  if (workspaceId) {
    headers["x-workspace-id"] = workspaceId;
  }
  if (body) {
    headers["content-type"] = "application/json";
  }
  const response = await fetch(`${base}/api/v1${path}`, {
    method: body ? "POST" : "GET",
    headers,
    body: body ? JSON.stringify(body) : undefined,
  });
  assert.equal(response.status, 200, `${path}: ${await response.clone().text()}`);
  return response.json();
}

async function sendTrace(client, project, trace) {
  const startedAt = Date.now() - trace.agoMs;
  const run = new RunTree({
    name: trace.name,
    // Token usage is read from the outputs of an llm run.
    run_type: "llm",
    project_name: project,
    client,
    tracingEnabled: true,
    inputs: { question: trace.input ?? trace.name },
    start_time: startedAt,
    tags: trace.tags,
  });
  await run.postRun();
  if (trace.child) {
    const child = run.createChild({
      name: trace.child,
      run_type: "llm",
      inputs: { prompt: childWord },
      start_time: startedAt + 1,
    });
    await child.postRun();
    await child.end({ text: "ok" }, undefined, startedAt + 2);
    await child.patchRun();
  }
  if (!trace.open) {
    const usage = { input_tokens: trace.tokens, output_tokens: 0, total_tokens: trace.tokens };
    await run.end(
      { answer: "done", usage_metadata: usage },
      trace.error,
      startedAt + trace.latencyMs,
    );
    await run.patchRun();
  }
}

async function runsIn(base, workspaceId, projectId, key) {
  const to = new Date(Date.now() + 60_000).toISOString();
  const from = new Date(Date.now() - 2 * 3_600_000).toISOString();
  const page = await api(base, "/runs/query", {
    key,
    workspaceId,
    body: {
      project_ids: [projectId],
      time_range: { from, to },
      root_only: true,
      limit: 100,
    },
  });
  return page.items.length;
}

async function projectByName(base, workspaceId, name, key) {
  const page = await api(base, `/projects?name_contains=${encodeURIComponent(name)}`, {
    workspaceId,
    key,
  });
  return page.items.find((item) => item.name === name);
}

/** Sends the traces every test reads, and waits until they can be read. */
async function seed() {
  const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
  const traces = [];
  for (let index = 0; index < OK_TRACES; index += 1) {
    traces.push({
      name: `step-${String(index).padStart(2, "0")}`,
      agoMs: 60_000 + index * 1000,
      latencyMs: 100 + index * 10,
      tokens: 10 + index,
    });
  }
  for (let index = 0; index < FAILED_TRACES; index += 1) {
    traces.push({
      name: `failing-${index}`,
      agoMs: 30_000 + index * 1000,
      latencyMs: 5000,
      tokens: 1,
      error: "deliberate failure",
      tags: ["ui-failed"],
    });
  }
  traces.push({ name: "still-open", agoMs: 20_000, open: true });
  traces.push({
    name: "with-needle",
    agoMs: 10_000,
    latencyMs: 20_000,
    tokens: 3118,
    input: `what is the ${needle}?`,
    child: "needle-child",
  });
  for (const trace of traces) {
    await sendTrace(client, mainProject, trace);
  }
  await sendTrace(client, otherProject, {
    name: "other-project-trace",
    agoMs: 5000,
    latencyMs: 10,
    tokens: 1,
  });
  await client.awaitPendingTraceBatches();

  const second = new Client({ apiUrl: `${authEndpoint}/langsmith`, apiKey: apiKey() });
  await sendTrace(second, secondProject, {
    name: "second-workspace-trace",
    agoMs: 5000,
    latencyMs: 10,
    tokens: 1,
  });
  await second.awaitPendingTraceBatches();

  workspaces = (await api(endpoint, "/workspaces")).items;
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const project = await until(
    () => projectByName(endpoint, first.id, mainProject),
    "the main project is created",
  );
  mainProjectId = project.id;
  await until(
    async () => (await runsIn(endpoint, first.id, project.id)) === ALL_TRACES,
    "the traces can be read",
  );
}

before(async () => {
  if (skip) {
    return;
  }
  if (shots) {
    mkdirSync(shots, { recursive: true });
  }
  await seed();
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
});

/** A fresh page, with everything it did wrong gathered for `clean`. */
async function openPage(origin, options = {}) {
  const context = await browser.newContext({
    viewport: { width: 1360, height: 860 },
    colorScheme: "light",
    ...options,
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

const traces = (page) => page.getByRole("table", { name: "Traces" });
const rowNamed = (page, name) => traces(page).getByRole("row").filter({ hasText: name });
const header = (page, name) => traces(page).getByRole("button", { name, exact: true });
const loaded = (page) => page.locator("main output").first();

async function names(page) {
  const links = traces(page).getByRole("row").getByRole("link");
  return links.allTextContents();
}

async function loadedText(page, text) {
  await until(async () => (await loaded(page).textContent()) === text, `the count says ${text}`);
}

async function openMain(path = "") {
  const page = await openPage(endpoint);
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  await page.goto(`${endpoint}/w/${first.id}/p/${mainProjectId}/traces${path}`);
  await traces(page).waitFor();
  return page;
}

async function shot(page, name) {
  if (shots) {
    await page.screenshot({ path: join(shots, `${name}.png`) });
  }
}

test("the binary serves the embedded UI with its headers and caching", { skip }, async () => {
  const page = await fetch(`${endpoint}/w/any/deep/link`, { headers: { accept: "text/html" } });
  assert.equal(page.status, 200);
  assert.equal(page.headers.get("cache-control"), "no-cache");
  assert.equal(page.headers.get("content-security-policy"), CONTENT_SECURITY_POLICY);
  assert.equal(page.headers.get("x-content-type-options"), "nosniff");
  assert.equal(page.headers.get("cross-origin-opener-policy"), "same-origin");
  assert.equal(page.headers.get("cross-origin-embedder-policy"), "require-corp");
  assert.equal(page.headers.get("cross-origin-resource-policy"), "same-origin");
  assert.match(page.headers.get("content-type"), /^text\/html/);
  const html = await page.text();
  const assets = [...html.matchAll(/(?:src|href)="(\/assets\/[^"]+)"/g)].map((match) => match[1]);
  assert.ok(assets.length >= 2, html);
  const types = { js: /javascript/, css: /^text\/css/ };
  const urls = new Set(assets);

  for (const path of assets) {
    const response = await fetch(`${endpoint}${path}`);
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("cache-control"), "public, max-age=31536000, immutable");
    assert.match(response.headers.get("content-type"), types[path.split(".").pop()], path);
    assert.equal(response.headers.get("x-content-type-options"), "nosniff");
    assert.equal(response.headers.get("cross-origin-resource-policy"), "same-origin");
    assert.equal(response.headers.get("content-security-policy"), null, path);
    if (path.endsWith(".css")) {
      for (const match of (await response.text()).matchAll(/url\(([^)]+)\)/g)) {
        urls.add(match[1].replace(/["']/g, ""));
      }
    }
  }
  const fonts = [...urls].filter((url) => url.endsWith(".woff2"));
  assert.equal(fonts.length, 8, [...urls].join(" "));
  for (const path of fonts) {
    const response = await fetch(`${endpoint}${path}`);
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("content-type"), "font/woff2");
    assert.equal(response.headers.get("cache-control"), "public, max-age=31536000, immutable");
  }

  const script = await fetch(`${endpoint}/theme-init.js`);
  assert.equal(script.status, 200);
  assert.equal(script.headers.get("cache-control"), "no-cache");

  const unknown = await fetch(`${endpoint}/assets/no-such-file.js`);
  assert.equal(unknown.status, 404);
  const unknownApi = await fetch(`${endpoint}/api/v1/no-such-path`, {
    headers: { accept: "text/html" },
  });
  assert.equal(unknownApi.status, 404);
  assert.ok((await unknownApi.json()).error);

  for (const name of ["OFL-Inter.txt", "OFL-JetBrains-Mono.txt", "NOTICE.txt"]) {
    const response = await fetch(`${endpoint}/fonts/${name}`);
    assert.equal(response.status, 200, name);
    assert.match(response.headers.get("content-type"), /^text\/plain/);
  }
});

test(
  "local mode opens a project without signing in, and shows the runs sent",
  { skip },
  async () => {
    const page = await openPage(endpoint);
    await page.goto(`${endpoint}/`);
    await page.getByRole("heading", { name: "Traces" }).waitFor();
    assert.match(page.url(), /\/w\/[^/]+\/p\/[^/]+\/traces/);

    await page.getByRole("button", { name: /^Switch workspace or project/ }).click();
    await page.getByLabel("Find a project").fill(mainProject);
    await page.getByRole("link", { name: mainProject }).click();
    await traces(page).waitFor();
    await until(async () => page.url().includes(mainProjectId), "the URL names the project");
    await loadedText(page, `${PAGE_SIZE} loaded, more to load`);

    const failed = rowNamed(page, "failing-0");
    await failed.waitFor();
    assert.match(await failed.textContent(), /error/);
    const needleRow = rowNamed(page, "with-needle");
    const cells = await needleRow.getByRole("cell").allTextContents();
    assert.equal(cells[0], "with-needle");
    assert.equal(cells[1], "ok");
    assert.match(cells[2], /ago|just now/);
    assert.equal(cells[3], "20.00 s");
    assert.equal(cells[4], "3,118");
    assert.equal(cells[5], "-");
    const open = await rowNamed(page, "still-open").getByRole("cell").allTextContents();
    assert.equal(open[1], "running");
    assert.equal(open[3], "-");

    await page.getByRole("button", { name: /^Switch workspace or project/ }).click();
    await page.getByLabel("Find a project").fill(otherProject);
    await page.getByRole("link", { name: otherProject }).click();
    await rowNamed(page, "other-project-trace").waitFor();
    await loadedText(page, "1 loaded");
    assert.deepEqual(await names(page), ["other-project-trace"]);
    await closePage(page);
  },
);

test("the workspace switch shows the other workspace's project", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("button", { name: /^Switch workspace or project/ }).click();
  await page.getByRole("link", { name: "ui-e2e-second" }).click();
  await until(
    async () => page.url().includes(workspaces.find((item) => item.name === "ui-e2e-second").id),
    "the URL names the workspace",
  );
  await page.getByRole("button", { name: /^Switch workspace or project/ }).click();
  await page.getByLabel("Find a project").fill(secondProject);
  await page.getByRole("link", { name: secondProject }).click();
  await rowNamed(page, "second-workspace-trace").waitFor();
  assert.deepEqual(await names(page), ["second-workspace-trace"]);
  await closePage(page);
});

test("search keeps the one trace that holds the word", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("searchbox", { name: "Search traces" }).fill(needle);
  await loadedText(page, "1 loaded");
  assert.deepEqual(await names(page), ["with-needle"]);
  assert.match(page.url(), new RegExp(`q=${needle}`));

  await page.getByRole("searchbox", { name: "Search traces" }).fill("nosuchword");
  await page.getByText("Nothing matches these filters").waitFor();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await loadedText(page, `${PAGE_SIZE} loaded, more to load`);
  assert.equal(await page.getByRole("searchbox", { name: "Search traces" }).inputValue(), "");
  await closePage(page);
});

test("a status filter and Errors only keep the failed traces", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("button", { name: "Filters" }).click();
  await page.getByLabel("Status").selectOption("error");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await loadedText(page, `${FAILED_TRACES} loaded`);
  assert.deepEqual((await names(page)).sort(), ["failing-0", "failing-1", "failing-2"]);
  await page.getByRole("button", { name: "Filters (1)" }).waitFor();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await loadedText(page, `${PAGE_SIZE} loaded, more to load`);

  await page.getByRole("button", { name: "Errors only" }).click();
  await loadedText(page, `${FAILED_TRACES} loaded`);
  await closePage(page);
});

test("a column sorts on the server, both ways", { skip }, async () => {
  const page = await openMain();
  await header(page, "Latency").click();
  await until(
    async () => (await names(page))[0] === "with-needle",
    "the longest trace comes first",
  );
  await header(page, /^Latency/).click();
  await until(async () => (await names(page))[0] === "step-00", "the shortest trace comes first");
  assert.match(page.url(), /sort=latency_ms/);
  assert.match(page.url(), /dir=asc/);
  await closePage(page);
});

test("scrolling reads the next page, and Refresh goes back to one", { skip }, async () => {
  const page = await openMain();
  await loadedText(page, `${PAGE_SIZE} loaded, more to load`);
  const scroller = traces(page).locator("xpath=..");
  await until(async () => {
    await scroller.evaluate((element) => element.scrollTo(0, element.scrollHeight));
    return (await loaded(page).textContent()) === `${ALL_TRACES} loaded`;
  }, "the second page arrives");
  const rendered = await traces(page).getByRole("row").count();
  assert.ok(rendered < ALL_TRACES + 1, `only the rows in view exist, not ${rendered}`);

  await page.getByRole("button", { name: "Refresh" }).click();
  await loadedText(page, `${PAGE_SIZE} loaded, more to load`);
  await closePage(page);
});

test("Every run lists a child that Traces does not", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("searchbox", { name: "Search traces" }).fill(childWord);
  await page.getByText("Nothing matches these filters").waitFor();
  await page.getByRole("button", { name: "Every run" }).click();
  const runs = page.getByRole("table", { name: "Runs" });
  await runs.getByRole("row").filter({ hasText: "needle-child" }).waitFor();
  await closePage(page);
});

test("a filter the server refuses shows its reason in the panel", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("button", { name: "Filters" }).click();
  await page.getByLabel("Tag").fill("x".repeat(5000));
  await page.getByRole("button", { name: "Apply filters" }).click();
  const refusal = page.getByRole("form", { name: "Filters" }).getByRole("alert");
  await refusal.waitFor();
  assert.ok((await refusal.textContent()).length > 0);
  await shot(page, "refused-filter");
  await page.getByRole("button", { name: "Clear filters" }).click();
  await loadedText(page, `${PAGE_SIZE} loaded, more to load`);
  await closePage(page);
});

test("the theme changes, stays, and the fonts come from this origin", { skip }, async () => {
  const page = await openMain();
  await until(() => page.evaluate(() => document.fonts.check('13px "Inter"')), "Inter is loaded");
  const surface = () =>
    page.evaluate(() => ({
      theme: document.documentElement.dataset.theme,
      background: getComputedStyle(document.body).backgroundColor,
    }));
  assert.deepEqual(await surface(), { theme: "paper", background: "rgb(246, 243, 236)" });
  await page.evaluate(() => document.fonts.ready);
  const fonts = await page.evaluate(() => ({
    sans: getComputedStyle(document.querySelector("h1")).fontFamily,
    mono: getComputedStyle(document.querySelector("[role=cell] .font-mono")).fontFamily,
    loaded: [...document.fonts].filter((face) => face.status === "loaded").map((f) => f.family),
  }));
  assert.match(fonts.sans, /^Inter,/);
  assert.match(fonts.mono, /^"JetBrains Mono",/);
  assert.ok(fonts.loaded.includes("Inter"), fonts.loaded.join());
  assert.ok(
    fonts.loaded.some((family) => /JetBrains Mono/.test(family)),
    fonts.loaded.join(),
  );
  await shot(page, "traces-paper");

  await page.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("button", { name: "Night" }).click();
  assert.deepEqual(await surface(), { theme: "night", background: "rgb(25, 24, 21)" });
  await page.reload();
  await page.getByRole("button", { name: "Night", pressed: true }).waitFor();
  assert.deepEqual(await surface(), { theme: "night", background: "rgb(25, 24, 21)" });

  await page.goBack();
  await traces(page).waitFor();
  await page.getByRole("button", { name: "Filters" }).click();
  await page.evaluate(() => document.fonts.ready);
  await shot(page, "traces-night");
  await page.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("button", { name: "System" }).click();
  assert.equal((await surface()).theme, "paper");
  await closePage(page);
});

test(
  "at phone width the nav is behind Menu and the page does not scroll sideways",
  { skip },
  async () => {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    await page.goto(`${endpoint}/w/${first.id}/p/${mainProjectId}/traces`);
    await traces(page).waitFor();
    assert.equal(await page.getByRole("link", { name: "Settings" }).isVisible(), false);
    await page.getByRole("button", { name: "Menu" }).click();
    await page.getByRole("link", { name: "Settings" }).waitFor();
    await shot(page, "phone-menu");
    await page.getByRole("button", { name: "Menu" }).click();
    const widths = await page.evaluate(() => ({
      page: document.documentElement.scrollWidth,
      window: window.innerWidth,
    }));
    assert.equal(widths.page, widths.window);
    await shot(page, "phone-traces");
    await closePage(page);
  },
);

/** Asserts the page itself does not scroll sideways, whatever a table or dialog does. */
async function assertNoSidewaysScroll(page, where) {
  const widths = await page.evaluate(() => ({
    page: document.documentElement.scrollWidth,
    window: window.innerWidth,
  }));
  assert.equal(widths.page, widths.window, `${where}: the page scrolls sideways`);
  await assertFits(page.locator("main"), where);
}

/** That nothing inside an element makes it scroll sideways. */
async function assertFits(locator, where) {
  const { inner, box } = await locator.evaluate((element) => ({
    inner: element.scrollWidth,
    box: element.clientWidth,
  }));
  assert.ok(inner <= box, `${where}: ${inner} px of content in ${box} px`);
}

const settingsPath = (path) =>
  `/w/${workspaces.find((item) => item.name !== "ui-e2e-second").id}/settings/${path}`;

test("General renames the workspace, creates another and keeps it", { skip }, async () => {
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settingsPath("general")}`);
  const field = page.getByLabel("Workspace name", { exact: true });
  await field.waitFor();
  const original = await field.inputValue();
  assert.ok(original.length > 0);
  await shot(page, "settings-general");

  const renamed = `Renamed ${suffix}`;
  await field.fill(renamed);
  await field.press("Enter");
  await page.getByText("Name saved.").waitFor();
  await page.reload();
  await page.getByLabel("Workspace name", { exact: true }).waitFor();
  assert.equal(await page.getByLabel("Workspace name", { exact: true }).inputValue(), renamed);
  await page.getByLabel("Workspace name", { exact: true }).fill(original);
  await page.getByRole("button", { name: "Save name" }).click();
  await page.getByText("Name saved.").waitFor();

  const created = `ui-created-${suffix}`;
  await page.getByLabel("New workspace name").fill(created);
  await page.getByRole("button", { name: "Create workspace" }).click();
  await page.getByText(`Workspace ${created} created.`).waitFor();
  const table = page.getByRole("table", { name: "Workspaces" });
  await table.getByRole("link", { name: created }).waitFor();
  await table.getByRole("link", { name: created }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  assert.ok(!page.url().includes("/settings/"));
  await closePage(page);
});

test(
  "Settings stays within the width of a phone, in both themes, dialog open too",
  { skip },
  async () => {
    const page = await openPage(endpoint, {
      viewport: { width: 360, height: 740 },
      permissions: ["clipboard-read", "clipboard-write"],
    });
    const theme = () => page.evaluate(() => document.documentElement.dataset.theme);

    await page.goto(`${endpoint}${settingsPath("general")}`);
    await page.getByLabel("Workspace name", { exact: true }).waitFor();
    assert.equal(await theme(), "paper");
    await assertNoSidewaysScroll(page, "General, paper");
    await page.getByRole("button", { name: "Night" }).click();
    assert.equal(await theme(), "night");
    await assertNoSidewaysScroll(page, "General, night");
    await shot(page, "settings-general-phone-night");

    await page.getByRole("navigation", { name: "Settings sections" }).getByText("API keys").click();
    const nameField = page.getByLabel("Key name");
    await nameField.waitFor();
    await assertNoSidewaysScroll(page, "API keys, night");

    await nameField.fill(`phone-${suffix}`);
    await nameField.press("Enter");
    const dialog = page.getByRole("dialog", { name: "Your new API key" });
    await dialog.waitFor();
    const box = await dialog.boundingBox();
    assert.ok(box.x >= 16, `the dialog sits ${box.x} px from the edge`);
    assert.ok(box.x + box.width <= 360 - 16, "the dialog overflows the phone");
    await assertNoSidewaysScroll(page, "the key dialog, night");
    await shot(page, "settings-keys-dialog-phone-night");

    const shown = await dialog.getByRole("textbox").inputValue();
    assert.match(shown, /^orr_[a-z2-7]{12}_/);
    await dialog.getByRole("button", { name: "Copy" }).click();
    await dialog.getByText("Copied.").waitFor();
    const copied = await page.evaluate(() => navigator.clipboard.readText());
    assert.equal(copied, shown);
    assert.equal(
      await page.evaluate(
        (secret) => (document.cookie + JSON.stringify(localStorage)).includes(secret),
        shown,
      ),
      false,
    );
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    // A closed dialog stops matching before React drops the key from the page.
    await until(async () => !(await page.content()).includes(shown), "the key leaves the page");

    // A long unbroken name must not run out of a dialog, and a row covers its Revoke button.
    const longKey = `k${"x".repeat(199)}`;
    await nameField.fill(longKey);
    await nameField.press("Enter");
    await dialog.waitFor();
    await assertFits(dialog, "the key dialog with a long name");
    await dialog.getByRole("button", { name: "Done" }).click();
    await dialog.waitFor({ state: "detached" });
    const longRevoke = page.getByRole("button", { name: `Revoke ${longKey}` });
    assert.equal(
      await longRevoke.evaluate(
        (button) =>
          button.getBoundingClientRect().right <=
          button.closest("[role=row]").getBoundingClientRect().right + 0.5,
      ),
      true,
      "the Revoke button sits outside its row",
    );
    await longRevoke.click();
    const longConfirm = page.getByRole("dialog", { name: "Revoke this key?" });
    await longConfirm.waitFor();
    await assertFits(longConfirm, "the revoke dialog with a long name");
    await longConfirm.getByRole("button", { name: "Cancel" }).click();
    await longConfirm.waitFor({ state: "detached" });

    await page.getByRole("link", { name: "General", exact: true }).click();
    await page.getByRole("button", { name: "Paper" }).click();
    assert.equal(await theme(), "paper");
    await assertNoSidewaysScroll(page, "General, paper again");
    const longWorkspace = `w${"y".repeat(199)}`;
    await page.getByLabel("New workspace name").fill(longWorkspace);
    await page.getByRole("button", { name: "Create workspace" }).click();
    await page.getByText(`Workspace ${longWorkspace} created.`).waitFor();
    await assertNoSidewaysScroll(page, "General, after creating a long name");
    await page.getByRole("button", { name: "System" }).click();
    await closePage(page);
  },
);

test("API keys work by keyboard alone, with a visible focus ring", { skip }, async () => {
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settingsPath("api-keys")}`);
  const nameField = page.getByLabel("Key name");
  await nameField.waitFor();

  // From the top of the page, by Tab alone: every control takes the ring on the way.
  await page.locator("h1").focus();
  const focusedField = await until(async () => {
    await page.keyboard.press("Tab");
    return page.evaluate(() => {
      const element = document.activeElement;
      if (element?.tagName !== "INPUT") {
        return null;
      }
      const style = getComputedStyle(element);
      return {
        name: element.labels?.[0]?.textContent,
        outline: `${style.outlineStyle} ${style.outlineWidth}`,
      };
    });
  }, "Tab reaches the name field");
  assert.match(focusedField.name, /Key name/);
  assert.equal(focusedField.outline, "solid 2px");

  await page.keyboard.type(`keyboard-${suffix}`);
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog", { name: "Your new API key" });
  await dialog.waitFor();
  await until(
    () => page.evaluate(() => document.activeElement?.closest("dialog") !== null),
    "the dialog takes the focus",
  );
  await page.keyboard.press("Tab");
  const ring = await page.evaluate(() => {
    const style = getComputedStyle(document.activeElement);
    return `${style.outlineStyle} ${style.outlineWidth}`;
  });
  assert.equal(ring, "solid 2px");
  await page.keyboard.press("Escape");
  await dialog.waitFor({ state: "detached" });
  assert.equal(await page.evaluate(() => document.activeElement?.tagName), "INPUT");

  // Escape and Cancel give focus back to the Revoke button that opened the dialog.
  const revokeName = `Revoke keyboard-${suffix}`;
  const focused = () => page.evaluate(() => document.activeElement?.getAttribute("aria-label"));
  await page.getByRole("button", { name: revokeName }).focus();
  await page.keyboard.press("Enter");
  const confirm = page.getByRole("dialog", { name: "Revoke this key?" });
  await confirm.waitFor();
  await page.keyboard.press("Escape");
  // Escape closes the element at once, and React drops it when the close event arrives.
  await until(
    () => page.evaluate(() => document.querySelector("dialog") === null),
    "the closed dialog leaves the page",
  );
  assert.equal(await focused(), revokeName, "focus after Escape");
  await page.keyboard.press("Enter");
  await confirm.waitFor();
  // Cancel comes first in the dialog, so it holds the focus.
  await page.keyboard.press("Enter");
  await confirm.waitFor({ state: "detached" });
  assert.equal(await focused(), revokeName, "focus after Cancel");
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
      const parsed = JSON.parse(body || "{}");
      calls.push({ path: request.url, authorization: request.headers.authorization, ...parsed });
      if (parsed.model === "refused-model") {
        response.writeHead(401, { "content-type": "application/json" });
        response.end(JSON.stringify({ error: { message: "invalid api key" } }));
        return;
      }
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

const credentialsWorkspace = () => workspaces.find((item) => item.name !== "ui-e2e-second").id;

/** What a page could leak a secret into, other than memory, which unit tests cover. */
const pageSurfaces = (page) =>
  page.evaluate(() => [
    document.documentElement.outerHTML,
    window.location.href,
    JSON.stringify({ ...window.localStorage }),
    JSON.stringify({ ...window.sessionStorage }),
  ]);

async function assertSecretAbsent(page, secret, where) {
  const leaked = (await pageSurfaces(page)).some((text) => text.includes(secret));
  assert.equal(leaked, false, `${where}: the secret is in the page`);
}

async function recordConsole(page) {
  const lines = [];
  page.on("console", (message) => lines.push(message.text()));
  return lines;
}

test(
  "a provider credential is added, tested, rotated and deleted, and its key never comes back",
  { skip },
  async () => {
    const provider = await localProvider();
    const firstKey = `sk-fake-first-${suffix}`;
    const rotatedKey = `sk-fake-rotated-${suffix}`;
    const name = `local-${suffix}`;
    const page = await openPage(endpoint);
    const logged = await recordConsole(page);
    const responses = [];
    page.on("response", async (response) => {
      if (response.url().includes("/provider-credentials")) {
        responses.push(await response.text().catch(() => ""));
      }
    });
    const dialog = (title) => page.getByRole("dialog", { name: title });
    const row = () =>
      page.getByRole("table", { name: "Provider credentials" }).getByRole("row").filter({ hasText: name });

    await page.goto(`${endpoint}${settingsPath("credentials")}`);
    await page.getByText("No provider credentials yet").waitFor();
    await shot(page, "credentials-empty");

    await page.getByRole("button", { name: "New credential" }).click();
    const form = dialog("New provider credential");
    await form.waitFor();
    await form.getByLabel("Name", { exact: true }).fill(name);
    await form.getByLabel(/^Base URL/).fill(provider.baseUrl);
    await form.getByLabel("API key", { exact: true }).fill(firstKey);
    await form.getByLabel("Default model (optional)").fill("test-model");
    await form.getByRole("button", { name: "Add header" }).click();
    await form.getByLabel("Header 1 name").fill("X-Lab");
    await form.getByLabel("Header 1 value").fill("orrery");

    const typed = await form.getByLabel("API key", { exact: true }).evaluate((input) => ({
      value: input.value,
      attribute: input.getAttribute("value"),
      type: input.type,
    }));
    assert.equal(typed.value, firstKey);
    assert.equal(typed.attribute, null, "the secret is not in a DOM attribute");
    assert.equal(typed.type, "password");
    await assertSecretAbsent(page, firstKey, "while typing");

    await form.getByRole("button", { name: "Save credential" }).click();
    await page.getByText(`Credential ${name} added.`).waitFor();
    await row().waitFor();
    await shot(page, "credentials-list");
    await assertSecretAbsent(page, firstKey, "after saving");

    // A test call really reaches the provider, with the key that was stored.
    await row().getByRole("button", { name: `Test ${name}` }).click();
    const tester = dialog(`Test ${name}`);
    await tester.waitFor();
    await tester.getByRole("button", { name: "Send test call (spends money)" }).click();
    await tester.getByText("The test call worked.").waitFor();
    assert.equal(provider.calls.length, 1);
    assert.equal(provider.calls[0].path, "/v1/chat/completions");
    assert.equal(provider.calls[0].model, "test-model");
    assert.equal(provider.calls[0].authorization, `Bearer ${firstKey}`);
    await shot(page, "credentials-test-worked");

    // The provider refusing is a failed test, not a failure of the API.
    await tester.getByLabel("Model").fill("refused-model");
    await tester.getByRole("button", { name: "Send test call (spends money)" }).click();
    const refused = tester.getByRole("alert");
    await refused.getByText("The test call failed.").waitFor();
    assert.match(await refused.textContent(), /the provider answered 401/);
    assert.match(await refused.textContent(), /401/);
    assert.equal(await refused.getByText("Request id").count(), 0);
    await shot(page, "credentials-test-failed");

    // No worker runs in this stack, so the job stays queued, and polling reports that.
    const callsBefore = provider.calls.length;
    await tester.getByLabel("Model").fill("test-model");
    await tester.getByRole("button", { name: "Through worker" }).click();
    await tester.getByRole("button", { name: "Send test call (spends money)" }).click();
    await tester.getByText(/^Queued\. A worker must be running/).waitFor();
    assert.match(await tester.textContent(), /0 of 3/);
    await new Promise((resolve) => setTimeout(resolve, 4500));
    assert.equal(provider.calls.length, callsBefore, "a queued job called nothing");
    await tester.getByRole("button", { name: "Close" }).click();
    await tester.waitFor({ state: "detached" });

    // Rotation: the field starts empty, and the next call uses the new key.
    await row().getByRole("button", { name: `Edit ${name}` }).click();
    const editor = dialog("Edit credential");
    await editor.waitFor();
    const keyField = editor.getByLabel("New API key (empty keeps the stored one)");
    assert.equal(await keyField.inputValue(), "");
    assert.equal(await editor.getByLabel("Header 1 name").inputValue(), "X-Lab");
    await assertSecretAbsent(page, firstKey, "when editing");
    await keyField.fill(rotatedKey);
    await assertSecretAbsent(page, rotatedKey, "while rotating");
    await editor.getByRole("button", { name: "Save credential" }).click();
    await page.getByText(`Credential ${name} saved, and its key replaced.`).waitFor();

    await row().getByRole("button", { name: `Test ${name}` }).click();
    const retester = dialog(`Test ${name}`);
    await retester.getByRole("button", { name: "Send test call (spends money)" }).click();
    await retester.getByText("The test call worked.").waitFor();
    assert.equal(provider.calls.at(-1).authorization, `Bearer ${rotatedKey}`);
    await retester.getByRole("button", { name: "Close" }).click();
    await retester.waitFor({ state: "detached" });

    // A live evaluator holds the credential: delete refuses and says why.
    const listed = await api(endpoint, "/provider-credentials", {
      workspaceId: credentialsWorkspace(),
    });
    const stored = listed.items.find((item) => item.name === name);
    const evaluator = await fetch(`${endpoint}/api/v1/evaluators`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": credentialsWorkspace() },
      body: JSON.stringify({
        name: `holder-${suffix}`,
        kind: "llm_judge",
        provider_credential_id: stored.id,
        config: {
          model: "test-model",
          messages: [{ role: "user", content: "{{inputs.q}}" }],
          output_schema: { type: "object", properties: { good: { type: "boolean" } } },
        },
      }),
    });
    assert.equal(evaluator.status, 201);
    const { id: evaluatorId } = await evaluator.json();

    await row().getByRole("button", { name: `Delete ${name}` }).click();
    const confirm = dialog("Delete this credential?");
    await confirm.waitFor();
    await confirm.getByRole("button", { name: "Delete credential" }).click();
    const inUse = confirm.getByRole("alert");
    await inUse.getByText("That conflicts with the current state").waitFor();
    assert.match(await inUse.textContent(), /A live evaluator or running experiment uses/);
    await shot(page, "credentials-delete-in-use");
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await confirm.waitFor({ state: "detached" });

    const dropped = await fetch(`${endpoint}/api/v1/evaluators/${evaluatorId}`, {
      method: "DELETE",
      headers: { "x-workspace-id": credentialsWorkspace() },
    });
    assert.equal(dropped.status, 204);

    await row().getByRole("button", { name: `Delete ${name}` }).click();
    await confirm.waitFor();
    await confirm.getByRole("button", { name: "Delete credential" }).click();
    await confirm.waitFor({ state: "detached" });
    await page.getByText(`Credential ${name} deleted.`).waitFor();
    await page.getByText("No provider credentials yet").waitFor();

    for (const secret of [firstKey, rotatedKey]) {
      await assertSecretAbsent(page, secret, "after the whole journey");
      assert.ok(
        responses.every((text) => !text.includes(secret)),
        "a response returned the secret",
      );
      assert.ok(
        logged.every((text) => !text.includes(secret)),
        "the console printed the secret",
      );
    }
    await closePage(page);
    await provider.close();
  },
);

test("Provider credentials work by keyboard alone, at phone width, in night", { skip }, async () => {
  const page = await openPage(endpoint, {
    viewport: { width: 360, height: 740 },
    colorScheme: "dark",
  });
  await page.goto(`${endpoint}${settingsPath("credentials")}`);
  await page.getByRole("button", { name: "New credential" }).waitFor();
  await assertNoSidewaysScroll(page, "Credentials, night");
  assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), "night");

  const ringOf = () =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const focusedName = () =>
    page.evaluate(() => {
      const element = document.activeElement;
      return element?.labels?.[0]?.textContent ?? element?.textContent;
    });

  await page.locator("h1").focus();
  await until(async () => {
    await page.keyboard.press("Tab");
    return (await focusedName()) === "New credential";
  }, "Tab reaches New credential");
  assert.equal(await ringOf(), "solid 2px");
  await page.keyboard.press("Enter");
  const form = page.getByRole("dialog", { name: "New provider credential" });
  await form.waitFor();
  const box = await form.boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= 360, "the dialog fits the width");

  // The key field takes focus by Tab, with the ring, and accepts Enter to submit.
  const field = form.getByLabel("API key", { exact: true });
  await field.focus();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Shift+Tab");
  assert.equal(await ringOf(), "solid 2px");
  await form.getByLabel("Name", { exact: true }).fill(`keyboard-${suffix}`);
  await form.getByLabel(/^Base URL/).fill("https://api.openai.invalid/v1");
  await field.fill(`sk-fake-keyboard-${suffix}`);
  await shot(page, "credentials-form-phone-night");
  await page.keyboard.press("Enter");
  await page.getByText(`Credential keyboard-${suffix} added.`).waitFor();
  await assertSecretAbsent(page, `sk-fake-keyboard-${suffix}`, "after keyboard save");
  await assertNoSidewaysScroll(page, "Credentials, list on a phone");
  await shot(page, "credentials-list-phone-night");

  // Escape gives focus back to the control that opened the dialog.
  const edit = page.getByRole("button", { name: `Edit keyboard-${suffix}` });
  await edit.focus();
  await page.keyboard.press("Enter");
  const editor = page.getByRole("dialog", { name: "Edit credential" });
  await editor.waitFor();
  await editor.getByLabel("Name", { exact: true }).waitFor();
  await page.keyboard.press("Escape");
  await until(
    () => page.evaluate(() => document.querySelector("dialog") === null),
    "the closed dialog leaves the page",
  );
  assert.equal(
    await page.evaluate(() => document.activeElement?.getAttribute("aria-label")),
    `Edit keyboard-${suffix}`,
    "focus after Escape",
  );

  // Delete goes by keyboard too, and focus lands on New credential once the row is gone.
  await page.getByRole("button", { name: `Delete keyboard-${suffix}` }).focus();
  await page.keyboard.press("Enter");
  const confirm = page.getByRole("dialog", { name: "Delete this credential?" });
  await confirm.waitFor();
  await confirm.getByRole("button", { name: "Delete credential" }).focus();
  await page.keyboard.press("Enter");
  await confirm.waitFor({ state: "detached" });
  assert.equal(await focusedName(), "New credential");
  await closePage(page);
});

const credentialsPage = () => `${endpoint}${settingsPath("credentials")}`;

test("a long unbroken credential name stays within a phone once saved", { skip }, async () => {
  const name = `c${"x".repeat(199)}${suffix}`;
  const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
  await page.goto(credentialsPage());
  await page.getByRole("button", { name: "New credential" }).click();
  const form = page.getByRole("dialog", { name: "New provider credential" });
  await form.getByLabel("Name", { exact: true }).fill(name);
  await form.getByLabel(/^Base URL/).fill("https://api.openai.invalid/v1");
  await form.getByLabel("API key", { exact: true }).fill(`sk-fake-long-${suffix}`);
  await form.getByRole("button", { name: "Save credential" }).click();
  await page.getByText(`Credential ${name} added.`).waitFor();
  await assertNoSidewaysScroll(page, "after adding a long name");

  await page.getByRole("button", { name: `Delete ${name}` }).click();
  const confirm = page.getByRole("dialog", { name: "Delete this credential?" });
  await confirm.getByRole("button", { name: "Delete credential" }).click();
  await page.getByText(`Credential ${name} deleted.`).waitFor();
  await assertNoSidewaysScroll(page, "after deleting a long name");
  await closePage(page);
});

test("a field the server refuses comes into view with focus, at a phone's height", { skip }, async () => {
  const page = await openPage(endpoint, { viewport: { width: 360, height: 640 } });
  await page.goto(credentialsPage());
  await page.getByRole("button", { name: "New credential" }).click();
  const form = page.getByRole("dialog", { name: "New provider credential" });
  await form.getByLabel("Name", { exact: true }).fill(`refused-${suffix}`);
  const url = form.getByLabel(/^Base URL/);
  await url.fill("ftp://example.invalid/v1");
  await form.getByLabel("API key", { exact: true }).fill(`sk-fake-refused-${suffix}`);
  for (const row of [1, 2]) {
    await form.getByRole("button", { name: "Add header" }).click();
    await form.getByLabel(`Header ${row} name`).fill(`X-Row-${row}`);
  }
  await form.getByRole("button", { name: "Save credential" }).click();

  const refusal = form.getByRole("alert");
  await refusal.waitFor();
  const seen = await refusal.evaluate((element) => {
    const dialog = element.closest("dialog").getBoundingClientRect();
    const box = element.getBoundingClientRect();
    return { top: box.top - dialog.top, bottom: dialog.bottom - box.bottom };
  });
  assert.ok(seen.top >= 0 && seen.bottom >= 0, `the refusal is out of view: ${JSON.stringify(seen)}`);
  assert.equal(await url.evaluate((input) => input === document.activeElement), true);
  await page.keyboard.press("Escape");
  await closePage(page);
});

/** Stores a credential through the API; what it returns takes it away again. */
async function storedCredential(name, fields = {}) {
  const headers = { "content-type": "application/json", "x-workspace-id": credentialsWorkspace() };
  const created = await fetch(`${endpoint}/api/v1/provider-credentials`, {
    method: "POST",
    headers,
    body: JSON.stringify({
      name,
      provider: "openai_compatible",
      base_url: "https://api.openai.invalid/v1",
      api_key: `sk-fake-${suffix}`,
      ...fields,
    }),
  });
  assert.equal(created.status, 201);
  const { id } = await created.json();
  return async () => {
    const removed = await fetch(`${endpoint}/api/v1/provider-credentials/${id}`, {
      method: "DELETE",
      headers,
    });
    assert.equal(removed.status, 204);
  };
}

test("Enter held on a row's Test button does not send the call that costs money", { skip }, async () => {
  const name = `held-${suffix}`;
  const remove = await storedCredential(name, { default_model: "test-model" });
  const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
  const sent = [];
  page.on("request", (request) => {
    if (request.method() === "POST" && request.url().endsWith("/test")) {
      sent.push(request.url());
    }
  });
  await page.goto(credentialsPage());
  await page.getByRole("button", { name: `Test ${name}` }).focus();

  await page.keyboard.down("Enter");
  const tester = page.getByRole("dialog", { name: `Test ${name}` });
  await tester.waitFor();
  const model = tester.getByLabel("Model");
  await until(() => model.evaluate((input) => input === document.activeElement), "focus in Model");
  await page.keyboard.down("Enter");
  await page.keyboard.up("Enter");
  await new Promise((resolve) => setTimeout(resolve, 500));

  assert.deepEqual(sent, []);
  await tester.getByRole("button", { name: "Close" }).click();
  await tester.waitFor({ state: "detached" });
  await closePage(page);
  await remove();
});

test("each button of a credential's row is a target of at least 44 px", { skip }, async () => {
  const name = `target-${suffix}`;
  const remove = await storedCredential(name);
  const page = await openPage(endpoint);
  await page.goto(credentialsPage());
  for (const word of ["Test", "Edit", "Delete"]) {
    const box = await page.getByRole("button", { name: `${word} ${name}` }).boundingBox();
    assert.ok(box.width >= 44 && box.height >= 44, `${word} is ${box.width} by ${box.height} px`);
  }
  await closePage(page);
  await remove();
});

test("a hovered button in a hovered row shows that it is the one", { skip }, async () => {
  const name = `hover-${suffix}`;
  const remove = await storedCredential(name);
  const page = await openPage(endpoint);
  await page.goto(credentialsPage());
  const edit = page.getByRole("button", { name: `Edit ${name}` });
  const colour = () => edit.evaluate((button) => getComputedStyle(button).color);
  await page.getByRole("button", { name: `Test ${name}` }).hover();
  const atRest = await colour();

  await edit.hover();

  assert.notEqual(await colour(), atRest, "the hovered button looks like its neighbours");
  await closePage(page);
  await remove();
});

test("without a master key, saving a credential says an operator must act", { skip }, async () => {
  const page = await openPage(authEndpoint);
  await page.goto(`${authEndpoint}/`);
  await page.getByLabel("API key").fill(apiKey());
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  await page.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("navigation", { name: "Settings sections" }).getByText("Provider credentials").click();
  await page.getByRole("button", { name: "New credential" }).click();
  const form = page.getByRole("dialog", { name: "New provider credential" });
  await form.waitFor();
  const secret = `sk-fake-unsaved-${suffix}`;
  await form.getByLabel("Name", { exact: true }).fill(`nokey-${suffix}`);
  await form.getByLabel(/^Base URL/).fill("https://api.openai.invalid/v1");
  await form.getByLabel("API key", { exact: true }).fill(secret);

  await form.getByRole("button", { name: "Save credential" }).click();

  const alert = form.getByRole("alert");
  await alert.getByText("An operator is needed").waitFor();
  assert.match(await alert.textContent(), /ORRERY_MASTER_KEY/);
  assert.equal(await alert.getByRole("button", { name: "Try again" }).count(), 0);
  assert.equal(await form.getByLabel("Name", { exact: true }).inputValue(), `nokey-${suffix}`);
  await assertSecretAbsent(page, secret, "after a refused save");
  await shot(page, "credentials-no-master-key");
  await closePage(page);
});

const focusedText = (page) =>
  page.evaluate(() => document.activeElement?.textContent?.trim() ?? "");
const ringAt = (page) =>
  page.evaluate(() => {
    const style = getComputedStyle(document.activeElement);
    return `${style.outlineStyle} ${style.outlineWidth}`;
  });

test("Feedback keys work by keyboard alone, at phone width, in night", { skip }, async () => {
  const key = `score/${suffix}`;
  const page = await openPage(endpoint, {
    viewport: { width: 360, height: 740 },
    colorScheme: "dark",
  });
  await page.goto(`${endpoint}${settingsPath("feedback-keys")}`);
  await page.getByRole("button", { name: "New feedback key" }).waitFor();
  await assertNoSidewaysScroll(page, "Feedback keys, night");

  await page.locator("h1").focus();
  await until(async () => {
    await page.keyboard.press("Tab");
    return (await focusedText(page)) === "New feedback key";
  }, "Tab reaches New feedback key");
  assert.equal(await ringAt(page), "solid 2px");
  await page.keyboard.press("Enter");
  const form = page.getByRole("dialog", { name: "New feedback key" });
  await form.waitFor();
  const box = await form.boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= 360, "the dialog fits the width");

  await form.getByLabel("Key", { exact: true }).fill(key);
  await form.getByLabel("Lowest score (optional)").fill("0");
  await form.getByLabel("Highest score (optional)").fill("1");
  await shot(page, "feedback-keys-form-phone-night");
  await page.keyboard.press("Enter");
  await page.getByText(`Key ${key} added.`).waitFor();
  await page.getByRole("table", { name: "Feedback keys" }).getByText("0 to 1").waitFor();
  await assertNoSidewaysScroll(page, "Feedback keys, list on a phone");
  await shot(page, "feedback-keys-list-phone-night");

  // A categorical replacement through Edit, whose rows fit the width too.
  const edit = page.getByRole("button", { name: `Edit ${key}` });
  await edit.focus();
  await page.keyboard.press("Enter");
  const editor = page.getByRole("dialog", { name: `Edit ${key}` });
  await editor.waitFor();
  await editor.getByLabel("Type").selectOption("categorical");
  await editor.getByRole("button", { name: "Add row" }).click();
  await editor.getByRole("button", { name: "Add row" }).click();
  await editor.getByLabel("Row 1 value").fill("0");
  await editor.getByLabel("Row 1 label (optional)").fill("no");
  await editor.getByLabel("Row 2 value").fill("1");
  await editor.getByLabel("Row 2 label (optional)").fill("yes");
  await assertNoSidewaysScroll(page, "Feedback keys, editor with rows");
  await editor.getByRole("button", { name: "Save key" }).click();
  await page.getByText(`Key ${key} saved.`).waitFor();
  await page.getByRole("table", { name: "Feedback keys" }).getByText("2 categories").waitFor();

  // The server's own refusal: a row whose value repeats is marked in the dialog.
  await edit.focus();
  await page.keyboard.press("Enter");
  await editor.waitFor();
  await editor.getByLabel("Row 2 value").fill("0");
  await page.keyboard.press("Enter");
  await editor.getByRole("alert").waitFor();
  assert.match(await editor.getByRole("alert").textContent(), /\S/);
  await page.keyboard.press("Escape");
  await editor.waitFor({ state: "detached" });
  assert.equal(
    await page.evaluate(() => document.activeElement?.getAttribute("aria-label")),
    `Edit ${key}`,
    "focus after Escape",
  );

  // Delete, by keyboard, and focus lands on the button that stays.
  await page.getByRole("button", { name: `Delete ${key}` }).focus();
  await page.keyboard.press("Enter");
  const confirm = page.getByRole("dialog", { name: "Delete this key?" });
  await confirm.waitFor();
  await confirm.getByRole("button", { name: "Delete key" }).focus();
  await page.keyboard.press("Enter");
  await confirm.waitFor({ state: "detached" });
  assert.equal(await focusedText(page), "New feedback key");
  await page.getByText(`Key ${key} deleted.`).waitFor();
  await closePage(page);
});

test("a model price is added, and the server's refusal marks its pattern", { skip }, async () => {
  const pattern = `^browser-${suffix}$`;
  const page = await openPage(endpoint);
  await page.goto(`${endpoint}${settingsPath("prices")}`);
  await page.getByRole("button", { name: "New price" }).click();
  const form = page.getByRole("dialog", { name: "New model price" });
  await form.waitFor();
  assert.match(await form.textContent(), /never changed or removed/);
  await form.getByLabel("Model pattern").fill("(");
  await form.getByLabel("Input, USD per million tokens").fill("1.5");
  await form.getByLabel("Output, USD per million tokens").fill("2");
  await form.getByRole("button", { name: "Add price" }).click();
  const field = form.getByLabel("Model pattern");
  await until(
    async () => (await field.getAttribute("aria-invalid")) === "true",
    "the refused pattern is marked",
  );
  await until(
    () => field.evaluate((element) => element === document.activeElement),
    "focus moves to the refused pattern",
  );
  await field.fill(pattern);
  await form.getByRole("button", { name: "Add token type" }).first().click();
  await form.getByLabel("Input token types (optional): row 1 token type").fill("cache_read");
  await form.getByLabel("Input token types (optional): row 1 USD per million").fill("0.5");
  await form.getByRole("button", { name: "Add price" }).click();
  await page.getByText(`Price for ${pattern} added. It applies to events received from now on.`).waitFor();
  const row = page.getByRole("table", { name: "Model prices" }).getByRole("row", { name: new RegExp(`browser-${suffix}`) });
  await row.waitFor();
  assert.match(await row.textContent(), /\$1\.5/);
  assert.match(await row.textContent(), /in cache_read \$0\.5/);
  assert.match(await row.textContent(), /this workspace/);
  await shot(page, "prices-list");
  // Each row holds a button, so the wide table needs no unnamed Tab stop of its own.
  await page.getByRole("button", { name: "New price" }).focus();
  await page.keyboard.press("Tab");
  const firstStop = await page.evaluate(() => document.activeElement?.getAttribute("aria-label"));
  assert.match(firstStop ?? "", /^View /, "Tab goes from New price to the first row's View");
  await closePage(page);

  // At phone width the wide table scrolls by itself and the page does not.
  const phone = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme: "dark" });
  await phone.goto(`${endpoint}${settingsPath("prices")}`);
  await phone.getByRole("table", { name: "Model prices" }).waitFor();
  await assertNoSidewaysScroll(phone, "Model prices on a phone");
  await phone.getByRole("button", { name: "New price" }).click();
  const small = phone.getByRole("dialog", { name: "New model price" });
  await small.waitFor();
  const box = await small.boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= 360, "the price dialog fits the width");
  await assertNoSidewaysScroll(phone, "the price dialog on a phone");
  await shot(phone, "prices-form-phone-night");
  await closePage(phone);
});

test("a queued job is listed, filtered, cancelled and retried on its page", { skip }, async (t) => {
  const provider = await localProvider();
  t.after(() => provider.close());
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const headers = { "content-type": "application/json", "x-workspace-id": first.id };
  const created = await fetch(`${endpoint}/api/v1/provider-credentials`, {
    method: "POST",
    headers,
    body: JSON.stringify({
      name: `job-check-${suffix}`,
      provider: "openai_compatible",
      base_url: provider.baseUrl,
      api_key: `sk-fake-job-${suffix}`,
      default_model: "test-model",
    }),
  });
  assert.equal(created.status, 201, await created.clone().text());
  const credential = await created.json();
  // No worker runs in this stack, so the job stays queued and calls nothing.
  const tested = await fetch(`${endpoint}/api/v1/provider-credentials/${credential.id}/test`, {
    method: "POST",
    headers,
    body: JSON.stringify({ through_worker: true, max_tokens: 1 }),
  });
  assert.equal(tested.status, 202, await tested.clone().text());
  const job = await tested.json();

  const page = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme: "dark" });
  await page.goto(`${endpoint}${settingsPath("jobs")}?status=queued&kind=credential_check`);
  const table = page.getByRole("table", { name: "Jobs" });
  await table.waitFor();
  await page.getByRole("link", { name: job.id }).waitFor();
  assert.equal(await page.locator('select[name="status"]').inputValue(), "queued");
  await page.getByText(/Queued jobs wait for a worker/).waitFor();
  await assertNoSidewaysScroll(page, "Jobs on a phone");
  await shot(page, "jobs-list-phone-night");

  // A filter the server refuses is marked where it was typed.
  await page.getByLabel("Rule id").fill("not-a-uuid");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await until(
    async () => (await page.getByLabel("Rule id").getAttribute("aria-invalid")) === "true",
    "the refused rule id is marked",
  );
  await page.getByRole("button", { name: "Clear filters" }).click();
  await page.getByRole("link", { name: job.id }).waitFor();
  assert.equal(await page.locator('select[name="status"]').inputValue(), "");

  await page.getByRole("link", { name: job.id }).focus();
  await page.keyboard.press("Enter");
  await page.getByRole("heading", { name: "Job", level: 1 }).waitFor();
  await page.getByText("Queued. A worker must be running to take this job.").waitFor();
  assert.match(await page.getByRole("group", { name: "Payload" }).textContent(), /test-model/);
  await assertNoSidewaysScroll(page, "One job on a phone");
  await shot(page, "job-queued-phone-night");

  const act = async (button, title) => {
    await page.getByRole("button", { name: button }).focus();
    await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog", { name: title });
    await dialog.waitFor();
    await dialog.getByRole("button", { name: button }).focus();
    await page.keyboard.press("Enter");
    await dialog.waitFor({ state: "detached" });
    assert.equal(await focusedText(page), "All jobs", `focus after ${button}`);
  };
  await act("Cancel job", "Cancel this job?");
  await page.getByText("This job was cancelled.").waitFor();
  await act("Retry job", "Retry this job?");
  await page.getByText("Queued. A worker must be running to take this job.").waitFor();
  assert.deepEqual(provider.calls, [], "a queued job called nothing");

  // A job no longer in the database explains itself instead of a bare not found.
  await page.goto(`${endpoint}${settingsPath("jobs")}/${randomUUID()}`);
  await page.getByRole("alert").getByText(/compacted/).waitFor();
  await shot(page, "job-not-found-phone-night");
  await closePage(page);
});

test("a key created in Settings signs in, and revoking it signs out", { skip }, async () => {
  const page = await openPage(authEndpoint);
  await page.goto(`${authEndpoint}/`);
  await page.getByLabel("API key").fill(apiKey());
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  await page.getByRole("link", { name: "Settings" }).click();
  assert.equal(await page.getByLabel("New workspace name").count(), 0);
  await page.getByRole("navigation", { name: "Settings sections" }).getByText("API keys").click();
  const nameField = page.getByLabel("Key name");
  await nameField.waitFor();
  const name = `second-${suffix}`;
  await nameField.fill(name);
  await page.getByRole("button", { name: "Create key" }).click();
  const dialog = page.getByRole("dialog", { name: "Your new API key" });
  await dialog.waitFor();
  const made = await dialog.getByRole("textbox").inputValue();
  await dialog.getByRole("button", { name: "Done" }).click();
  await dialog.waitFor({ state: "detached" });
  await page.getByRole("table", { name: "API keys" }).getByText(name).waitFor();

  await page.getByRole("navigation", { name: "Settings sections" }).getByText("General").click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  await page.getByLabel("API key").fill(made);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  await page.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("navigation", { name: "Settings sections" }).getByText("API keys").click();
  const row = page
    .getByRole("table", { name: "API keys" })
    .getByRole("row")
    .filter({ hasText: name });
  await row.getByText("in use here").waitFor();
  // The name gives way on a narrow table, and the word stays inside its cell.
  await page.setViewportSize({ width: 360, height: 740 });
  assert.equal(
    await row
      .getByText("in use here")
      .evaluate(
        (word) =>
          word.getBoundingClientRect().right <=
          word.closest("[role=cell]").getBoundingClientRect().right + 0.5,
      ),
    true,
    "the word is clipped",
  );

  await row.getByRole("button", { name: `Revoke ${name}` }).click();
  const confirm = page.getByRole("dialog", { name: "Revoke this key?" });
  await confirm.getByText("the key this browser is signed in with").waitFor();
  await shot(page, "settings-revoke-in-use");
  await confirm.getByRole("button", { name: "Revoke key" }).click();

  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.length), 0);
  await closePage(page);
});

test("signing in takes a good key and refuses a bad one", { skip }, async () => {
  const page = await openPage(authEndpoint);
  await page.goto(`${authEndpoint}/`);
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.match(page.url(), /\/sign-in/);
  await shot(page, "sign-in");

  await page.getByLabel("API key").fill("orr_not_a_real_key");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByText("That key was refused.").waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.length), 0);

  await page.getByLabel("API key").fill(apiKey());
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  await page.getByRole("button", { name: /^Switch workspace or project/ }).click();
  await page.getByLabel("Find a project").fill(secondProject);
  await page.getByRole("link", { name: secondProject }).click();
  await rowNamed(page, "second-workspace-trace").waitFor();

  await page.reload();
  await rowNamed(page, "second-workspace-trace").waitFor();
  assert.ok(!page.url().includes(apiKey()));
  assert.equal(await page.evaluate(() => JSON.stringify(localStorage).includes("orr_")), false);
  await closePage(page);
});

test("a key refused later returns to sign-in, and back to the same page", { skip }, async () => {
  const page = await openPage(authEndpoint);
  await page.goto(`${authEndpoint}/`);
  await page.getByLabel("API key").fill(apiKey());
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  const before = new URL(page.url()).pathname;

  await page.evaluate(() => {
    for (const name of Object.keys(sessionStorage)) {
      sessionStorage.setItem(name, "orr_not_a_real_key");
    }
  });
  // The next poll of the first page, within 5 s, is refused.
  await page.getByRole("heading", { name: "Sign in" }).waitFor();
  assert.equal(await page.evaluate(() => sessionStorage.length), 0);
  assert.ok(decodeURIComponent(page.url()).includes(before), page.url());

  await page.getByLabel("API key").fill(apiKey());
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { name: "Traces" }).waitFor();
  assert.equal(new URL(page.url()).pathname, before);
  await closePage(page);
});
