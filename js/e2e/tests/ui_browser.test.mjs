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

/**
 * The window cannot scroll sideways by itself: the frame is overflow-hidden and `main`
 * is what scrolls, so a page wider than the screen shows up there.
 */
async function assertNoSidewaysScroll(page, where = "") {
  const place = where ? `${where}: ` : "";
  const widths = await page.evaluate(() => {
    const main = document.querySelector("main");
    return {
      document: document.documentElement.scrollWidth,
      window: window.innerWidth,
      mainContent: main.scrollWidth,
      main: main.clientWidth,
    };
  });
  assert.equal(widths.document, widths.window, `${place}the document must not scroll sideways`);
  assert.equal(widths.mainContent, widths.main, `${place}main must not scroll sideways`);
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
    assert.equal(cells[2], "-", "nobody has said what they think of the answer");
    assert.match(cells[3], /ago|just now/);
    assert.equal(cells[4], "20.00 s");
    assert.equal(cells[5], "3,118");
    assert.equal(cells[6], "-");
    const open = await rowNamed(page, "still-open").getByRole("cell").allTextContents();
    assert.equal(open[1], "running");
    assert.equal(open[4], "-");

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

test("Traces finds a trace by its child's text, and Every run lists the child", { skip }, async () => {
  const page = await openMain();
  await page.getByRole("searchbox", { name: "Search traces" }).fill(childWord);
  // A trace matches when any of its runs matches: docs/ui.md section 7.3.
  await page.getByRole("table", { name: "Traces" }).getByRole("row").filter({ hasText: "with-needle" }).waitFor();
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

test("a project id that is not a UUID reads as not found, at the gutter", { skip }, async () => {
  const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  await page.goto(`${endpoint}/w/${first.id}/p/not-a-uuid/traces?errors=true`);
  await page.getByText("Not found in this workspace").waitFor();
  assert.equal(await loaded(page).textContent(), "");
  const errorsOnly = await page.getByRole("button", { name: "Errors only" }).boundingBox();
  // The second line of the controls starts where the first one does.
  const filters = await page.getByRole("button", { name: "Filters", exact: true }).boundingBox();
  assert.ok(filters.y > errorsOnly.y, "the controls take two lines");
  assert.equal(errorsOnly.x, filters.x);
  await shot(page, "project-not-found");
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
  assert.deepEqual(await surface(), { theme: "paper", background: "rgb(243, 248, 253)" });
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
  assert.deepEqual(await surface(), { theme: "night", background: "rgb(16, 28, 41)" });
  await page.reload();
  await page.getByRole("button", { name: "Night", pressed: true }).waitFor();
  assert.deepEqual(await surface(), { theme: "night", background: "rgb(16, 28, 41)" });

  await page.goBack();
  await traces(page).waitFor();
  await page.getByRole("button", { name: "Filters" }).click();
  await page.evaluate(() => document.fonts.ready);
  await shot(page, "traces-night");
  await page.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("button", { name: "System" }).click();
  assert.equal((await surface()).theme, "paper");
  await page.emulateMedia({ colorScheme: "dark" });
  await until(async () => (await surface()).theme === "night", "System follows the browser");
  await page.getByRole("button", { name: "Light" }).click();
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
    await assertNoSidewaysScroll(page);
    await shot(page, "phone-traces");
    await closePage(page);
  },
);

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
    await page.getByRole("button", { name: "Light" }).click();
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

test("Projects by keyboard alone at 360 px, in paper and night", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const wide = assertNoSidewaysScroll;
  const focusRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const focused = (page) => page.evaluate(() => document.activeElement?.textContent?.trim());
  const focusedName = (page) => page.evaluate(() => document.activeElement?.getAttribute("name"));

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const name = `kb-${theme}-${suffix}`;
    const renamed = `${name}-renamed`;
    const page = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme });
    await page.goto(`${endpoint}/w/${first.id}/projects`);
    const table = page.getByRole("table", { name: "Projects" });
    await table.waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
    await wide(page);

    // The check can fail: something wider than the screen inside main is caught.
    await page.evaluate(() => {
      const probe = document.createElement("div");
      probe.id = "too-wide";
      probe.style.width = "2000px";
      probe.style.height = "1px";
      document.querySelector("main").append(probe);
    });
    await assert.rejects(wide(page), /main must not scroll sideways/);
    await page.evaluate(() => document.getElementById("too-wide").remove());

    // A touch target, at the shortest label a row has.
    const rowEdit = await page.getByRole("button", { name: /^Edit / }).first().boundingBox();
    assert.ok(rowEdit.width >= 44 && rowEdit.height >= 44, JSON.stringify(rowEdit));

    // In a hovered row the fill of the button is the row's own, so its text has to change.
    const hovered = page.getByRole("button", { name: /^Edit / }).first();
    const colour = () => hovered.evaluate((element) => getComputedStyle(element).color);
    const resting = await colour();
    await hovered.hover();
    assert.notEqual(await colour(), resting, "the button under the pointer shows it");
    await page.mouse.move(0, 0);

    // Tab to New project, with a ring on what the keyboard reached.
    for (let presses = 0; presses < 40 && (await focused(page)) !== "New project"; presses += 1) {
      await page.keyboard.press("Tab");
    }
    assert.equal(await focused(page), "New project");
    assert.equal(await focusRing(page), "solid 2px");

    // Create.
    await page.keyboard.press("Enter");
    await until(async () => (await focusedName(page)) === "name", "New project focuses Name");
    await page.keyboard.type(name);
    await page.keyboard.press("Tab");
    await page.keyboard.type("made by keyboard");
    await page.keyboard.press("Tab");
    assert.equal(await focused(page), "Create project");
    await page.keyboard.press("Enter");
    await table.getByRole("link", { name, exact: true }).waitFor();
    await until(async () => (await focused(page)) === "New project", "focus returns");
    await wide(page);

    // A taken name is marked on the field.
    await page.keyboard.press("Enter");
    await until(async () => (await focusedName(page)) === "name", "the form opens again");
    await page.keyboard.type(mainProject);
    await page.keyboard.press("Enter");
    await page.getByRole("alert").filter({ hasText: "has this name" }).waitFor();
    assert.equal(await page.locator('input[name="name"]').getAttribute("aria-invalid"), "true");
    await shot(page, `projects-${theme}-name-taken`);
    await page.getByRole("button", { name: "Cancel" }).focus();
    await page.keyboard.press("Enter");

    // Rename, from the row's own button, which scrolls into view inside the table.
    const edit = page.getByRole("button", { name: `Edit ${name}`, exact: true });
    await edit.focus();
    assert.equal(await focusRing(page), "solid 2px");
    await wide(page);
    await page.keyboard.press("Enter");
    await until(async () => (await focusedName(page)) === "name", "Edit focuses Name");
    await page.keyboard.press("ControlOrMeta+A");
    await page.keyboard.type(renamed);
    await page.keyboard.press("Enter");
    await table.getByRole("link", { name: renamed, exact: true }).waitFor();
    await shot(page, `projects-${theme}`);

    // Delete: the words of the contract, and the safe default.
    const remove = page.getByRole("button", { name: `Delete ${renamed}`, exact: true });
    await remove.focus();
    await page.keyboard.press("Enter");
    const panel = page.getByRole("region", { name: `Delete ${renamed}?` });
    await panel.waitFor();
    assert.match(await panel.textContent(), /stay readable by run and trace id/);
    assert.equal(await focused(page), "Cancel");
    await wide(page);
    await shot(page, `projects-${theme}-delete`);
    await page.keyboard.press("Shift+Tab");
    assert.equal(await focused(page), "Delete project");
    await page.keyboard.press("Enter");
    await until(
      async () => (await table.getByRole("link", { name: renamed, exact: true }).count()) === 0,
      "the project leaves the list at once",
    );
    await until(async () => (await focused(page)) === "New project", "focus moves away");
    await closePage(page);
  }
});

test("a project write that fails keeps the keyboard where it was", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
  const failure = {
    status: 500,
    contentType: "application/json",
    headers: { "x-request-id": "req-e2e" },
    body: JSON.stringify({ error: { code: "internal", message: "injected" } }),
  };
  // It takes a moment, as a real write does: Chromium drops the focus of a disabled
  // control at the next frame, so an instant answer would hide that.
  const writesFail = async (route) => {
    if (route.request().method() !== "POST" && route.request().method() !== "DELETE") {
      return route.continue();
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
    return route.fulfill(failure);
  };
  await page.route("**/api/v1/projects", writesFail);
  await page.route("**/api/v1/projects/*", writesFail);
  const focused = () => page.evaluate(() => document.activeElement?.textContent?.trim());
  const focusRing = () =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const alert = page.getByRole("alert").filter({ hasText: "Something went wrong in orrery" });
  const sending = page.getByText("Sending ...");
  const whileSending = async (label) => {
    await sending.waitFor();
    await page.waitForTimeout(100);
    assert.equal(await focused(), label);
  };
  const failsWithFocusOn = async (label) => {
    await page.keyboard.press("Enter");
    await whileSending(label);
    await alert.waitFor();
    assert.equal(await focused(), label);
    assert.equal(await focusRing(), "solid 2px");
    await page.getByRole("button", { name: "Try again" }).focus();
    await page.keyboard.press("Enter");
    await whileSending(label);
    await alert.waitFor();
    assert.equal(await focused(), label);
    assert.equal(await focusRing(), "solid 2px");
  };

  await page.goto(`${endpoint}/w/${first.id}/projects`);
  const table = page.getByRole("table", { name: "Projects" });
  await table.waitFor();

  await page.getByRole("button", { name: "New project" }).focus();
  await page.keyboard.press("Enter");
  await page.keyboard.type(`will-fail-${suffix}`);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  assert.equal(await focused(), "Create project");
  await failsWithFocusOn("Create project");
  await page.getByRole("button", { name: "Cancel" }).focus();
  await page.keyboard.press("Enter");

  await page.getByRole("button", { name: /^Delete / }).first().focus();
  await page.keyboard.press("Enter");
  await until(async () => (await focused()) === "Cancel", "Delete focuses Cancel");
  await page.keyboard.press("Shift+Tab");
  assert.equal(await focused(), "Delete project");
  await failsWithFocusOn("Delete project");
  await closePage(page);
});

const stepsGrid = (page) => page.getByRole("treegrid", { name: "Steps" });
const stepNamed = (page, name) =>
  stepsGrid(page)
    .getByRole("row")
    .filter({ has: page.getByRole("link", { name, exact: true }) });
const detailPanel = (page) => page.getByRole("complementary", { name: "Step detail" });

/** Opens a trace of the main project the way a reader does: from its row in the list. */
async function openTraceRow(page, name) {
  await rowNamed(page, name).getByRole("link", { name, exact: true }).click();
  await stepsGrid(page).waitFor();
}

test("a trace opens from the list with its tree, its detail and a worker", { skip }, async () => {
  const page = await openMain();
  await openTraceRow(page, "with-needle");

  await page.getByRole("heading", { level: 1, name: "with-needle" }).waitFor();
  await stepNamed(page, "needle-child").waitFor();
  await page.getByRole("link", { name: "All traces" }).waitFor();
  assert.match(await page.locator("main header").textContent(), /3,118 tokens/);

  // The root is the first real run, so the panel opens on it, and its payload comes through
  // the worker: the content security policy must let that run.
  const panel = detailPanel(page);
  await panel.getByRole("heading", { level: 2, name: "with-needle" }).waitFor();
  await panel.getByRole("group", { name: "Input" }).filter({ hasText: needle }).waitFor();
  await until(async () => page.workers().length > 0, "a Web Worker decodes the run");

  await stepNamed(page, "needle-child").getByRole("link", { name: "needle-child" }).click();
  await panel.getByRole("heading", { level: 2, name: "needle-child" }).waitFor();
  await until(async () => /[?&]step=/.test(page.url()), "the URL names the step");
  await shot(page, "trace-tree-detail-paper");
  await closePage(page);
});

test("a run whose parent never arrived is a marked root in the list and the tree", { skip }, async () => {
  // A killed agent (ADR 0041): its root never leaves the process, its finished tool did.
  const project = `ui-orphan-${suffix}`;
  const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
  const startedAt = Date.now() - 5000;
  const lost = new RunTree({
    name: "lost-root",
    run_type: "chain",
    project_name: project,
    client,
    tracingEnabled: true,
    start_time: startedAt,
  });
  const tool = lost.createChild({
    name: "surviving-tool",
    run_type: "tool",
    inputs: { q: 1 },
    start_time: startedAt + 1,
  });
  await tool.postRun();
  await tool.end({ ok: true }, undefined, startedAt + 2);
  await tool.patchRun();
  await client.awaitPendingTraceBatches();
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const found = await until(
    () => projectByName(endpoint, first.id, project),
    "the orphan's project is created",
  );
  // The stack's settle window is two seconds (scripts/ui-e2e.sh).
  await until(
    async () => (await runsIn(endpoint, first.id, found.id)) === 1,
    "the root-only list holds the orphan",
  );

  const page = await openPage(endpoint);
  // A sort other than time reads root runs from queryRuns, which marks the orphan.
  await page.goto(`${endpoint}/w/${first.id}/p/${found.id}/traces?sort=latency_ms`);
  const row = rowNamed(page, "surviving-tool");
  await row.waitFor();
  assert.match(await row.textContent(), /parent missing/);
  await openTraceRow(page, "surviving-tool");
  await until(
    async () => /Parent missing/.test(await stepNamed(page, "surviving-tool").textContent()),
    "the tree marks the run under the placeholder",
  );
  await stepsGrid(page).getByText("not received").waitFor();
  await shot(page, "trace-parent-missing-paper");
  await closePage(page);
});

test("a failed trace says what failed and where", { skip }, async () => {
  const page = await openMain();
  await openTraceRow(page, "failing-0");

  await page.locator("main header").getByText("1 step failed").waitFor();
  const panel = detailPanel(page);
  await panel.getByText("deliberate failure").waitFor();
  assert.match(await stepNamed(page, "failing-0").textContent(), /error/);
  await shot(page, "trace-failed-paper");
  await closePage(page);
});

test("an open trace reads running, and is polled while it is open", { skip }, async () => {
  const page = await openMain();
  await openTraceRow(page, "still-open");

  const row = stepNamed(page, "still-open");
  assert.match(await row.textContent(), /running/);
  const panel = detailPanel(page);
  await panel.getByText("No output yet").waitFor();
  await panel.getByText(/Last event/).waitFor();

  const reads = [];
  page.on("request", (request) => {
    if (/\/api\/v1\/traces\//.test(request.url())) {
      reads.push(request.url());
    }
  });
  await until(async () => reads.length >= 2, "the tree is polled", 10_000);
  await closePage(page);
});

test("the trace screen by keyboard alone at 360 px, in paper and night", { skip }, async () => {
  const focusRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const focusedStep = (page) =>
    page.evaluate(() => document.activeElement?.getAttribute?.("data-step") ?? null);
  const focusedName = (page) =>
    page.evaluate(() => document.activeElement?.querySelector("a")?.textContent ?? null);

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme });
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    await page.goto(`${endpoint}/w/${first.id}/p/${mainProjectId}/traces`);
    await traces(page).waitFor();
    await openTraceRow(page, "with-needle");
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
    await assertNoSidewaysScroll(page);

    // Tab reaches a step row, with a ring on it.
    for (let presses = 0; presses < 50 && (await focusedStep(page)) === null; presses += 1) {
      await page.keyboard.press("Tab");
    }
    assert.ok(await focusedStep(page), "Tab reaches a step of the tree");
    assert.equal(await focusRing(page), "solid 2px");

    // Right on an open row moves to the child, Left returns, Left again collapses.
    await page.keyboard.press("ArrowRight");
    assert.equal(await focusedName(page), "needle-child");
    await page.keyboard.press("ArrowLeft");
    assert.equal(await focusedName(page), "with-needle");
    await page.keyboard.press("ArrowLeft");
    await until(
      async () =>
        (await stepNamed(page, "with-needle").getAttribute("aria-expanded")) === "false",
      "Left collapses",
    );
    await page.keyboard.press("ArrowRight");
    await page.keyboard.press("ArrowRight");
    assert.equal(await focusedName(page), "needle-child");

    // Enter selects, and the URL follows.
    await page.keyboard.press("Enter");
    await detailPanel(page).getByRole("heading", { level: 2, name: "needle-child" }).waitFor();
    assert.match(page.url(), /[?&]step=/);

    // More opens by keyboard, and what it holds stays inside the width of the screen.
    const more = detailPanel(page).getByText("More", { exact: true });
    await more.focus();
    assert.equal(await focusRing(page), "solid 2px");
    await page.keyboard.press("Enter");
    await detailPanel(page).getByText("Identifiers").waitFor();
    await assertNoSidewaysScroll(page);
    await shot(page, `trace-phone-${theme}`);
    await closePage(page);
  }
});

test("a trace of fifty thousand steps stays usable", { skip }, async () => {
  const page = await openPage(endpoint);
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const traceId = randomUUID();
  const start = Date.parse("2026-11-07T11:58:00Z");
  const runs = Array.from({ length: 50_000 }, (_, index) => ({
    id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
    project_id: mainProjectId,
    name: `step-${index}`,
    status: "success",
    start_time: new Date(start + index).toISOString(),
    end_time: new Date(start + index + 50).toISOString(),
    latency_ms: 50,
    dotted_order: `${index}`,
    depth: index === 0 ? 0 : 1,
    placeholder: false,
  }));
  const tree = {
    trace_id: traceId,
    runs,
    run_count: 61_000,
    start_time: runs[0].start_time,
    end_time: runs.at(-1).end_time,
  };
  await page.route(`**/api/v1/traces/${traceId}`, (route) => route.fulfill({ json: tree }));

  await page.goto(`${endpoint}/w/${first.id}/traces/${traceId}`);
  await stepNamed(page, "step-0").waitFor();
  await page.getByText(/First 50,000 of 61,000 steps/).waitFor();
  assert.ok(page.workers().length > 0, "the row list was prepared in a worker");
  assert.ok((await stepsGrid(page).locator("[data-step]").count()) < 100);

  // End reaches the last row by keyboard, and only rows around it are in the page.
  await stepNamed(page, "step-0").focus();
  await page.keyboard.press("End");
  await stepNamed(page, `step-${50_000 - 1}`).waitFor();
  await until(
    async () =>
      (await page.evaluate(() => document.activeElement?.querySelector("a")?.textContent)) ===
      `step-${50_000 - 1}`,
    "focus reaches the last row",
  );
  assert.ok((await stepsGrid(page).locator("[data-step]").count()) < 100);
  await closePage(page);
});

test(
  "a long trace keeps the keyboard's row in view, and long names on the page",
  { skip },
  async () => {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 740 } });
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const traceId = randomUUID();
    const start = Date.parse("2026-11-07T11:58:00Z");
    const longName = `agent.${"unbroken_segment.".repeat(6)}end`;
    const idOf = (index) => `00000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`;
    const runs = Array.from({ length: 400 }, (_, index) => ({
      id: idOf(index),
      project_id: mainProjectId,
      name: index === 0 ? longName : `step-${index}`,
      status: "success",
      start_time: new Date(start + index).toISOString(),
      end_time: new Date(start + index + 50).toISOString(),
      latency_ms: 50,
      dotted_order: `${index}`,
      depth: index === 0 ? 0 : 1,
      placeholder: false,
    }));
    const tree = {
      trace_id: traceId,
      runs,
      run_count: runs.length,
      start_time: runs[0].start_time,
      end_time: runs.at(-1).end_time,
    };
    await page.route(`**/api/v1/traces/${traceId}`, (route) => route.fulfill({ json: tree }));
    await page.route(`**/api/v1/projects/${mainProjectId}`, async (route) => {
      const response = await route.fetch();
      const json = { ...(await response.json()), name: "project_".repeat(30) };
      await route.fulfill({ response, json });
    });
    const url = `${endpoint}/w/${first.id}/traces/${traceId}`;

    /** The row's top and bottom against the part of the scroller not under the column heads. */
    const placeOf = (selector) =>
      page.evaluate((target) => {
        const row = document.querySelector(target).getBoundingClientRect();
        const scroller = document.querySelector('[role="treegrid"]').parentElement;
        const heads = document.querySelector('[role="treegrid"] [role="rowgroup"]');
        const top = heads.getBoundingClientRect().bottom;
        const bottom = scroller.getBoundingClientRect().top + scroller.clientHeight;
        return { above: top - row.top, below: row.bottom - bottom };
      }, selector);
    const assertWhole = ({ above, below }, what) => {
      assert.ok(above <= 0.5, `${what}: ${above} px under the heads`);
      assert.ok(below <= 0.5, `${what}: ${below} px below the view`);
    };

    await page.goto(url);
    await stepNamed(page, longName).waitFor();
    await page.getByText(/^in project_/).waitFor();
    await assertNoSidewaysScroll(page);

    // Every press along the bottom edge shows the whole of the row and its ring.
    await stepNamed(page, longName).focus();
    for (let presses = 0; presses < 12; presses += 1) {
      await page.keyboard.press("ArrowDown");
      await until(
        async () =>
          (await page.evaluate(() => document.activeElement?.getAttribute("data-step") ?? "")) ===
          idOf(presses + 1),
        "focus moves to the next row",
      );
      assertWhole(await placeOf("[data-step]:focus"), `row ${presses + 1}`);
    }

    // PageDown keeps the focus on a row, in view.
    await page.keyboard.press("PageDown");
    await page.keyboard.press("PageDown");
    await until(async () => {
      const id = await page.evaluate(() => document.activeElement?.getAttribute("data-step"));
      return id && Number(id.slice(-12)) > 13;
    }, "PageDown keeps the focus on a row further down");
    // The focus moves before the scroll has landed, so what must end whole is awaited.
    await until(async () => {
      const place = await placeOf("[data-step]:focus");
      return place.above <= 0.5 && place.below <= 0.5;
    }, "the row PageDown focused is whole");

    // A deep link opens with the step's row whole.
    await page.goto(`${url}?step=${idOf(300)}`);
    await page.locator(`[data-step="${idOf(300)}"]`).waitFor();
    // Whatever the panel below shows, the tree keeps its height: 55% of this 740 px window.
    await detailPanel(page).locator("h2, [role=alert]").first().waitFor();
    assert.equal(
      await page.evaluate(
        () => document.querySelector('[role="treegrid"]').parentElement.clientHeight,
      ),
      407,
    );
    await until(async () => {
      const place = await placeOf(`[data-step="${idOf(300)}"]`);
      return place.above <= 0.5 && place.below <= 0.5;
    }, "the selected step's row is whole");
    await closePage(page);
  },
);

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

async function sendTurn(client, project, threadId, turn) {
  const startedAt = Date.now() - turn.agoMs;
  const run = new RunTree({
    name: turn.name,
    run_type: "chain",
    project_name: project,
    client,
    tracingEnabled: true,
    inputs: { question: turn.input },
    start_time: startedAt,
    extra: { metadata: { thread_id: threadId } },
  });
  await run.postRun();
  if (!turn.open) {
    await run.end({ answer: turn.output }, turn.error, startedAt + 200);
    await run.patchRun();
  }
}

test("Threads by keyboard alone at 360 px, in paper and night", { skip }, async () => {
  const threadsProject = `ui-threads-${suffix}`;
  const failedThread = `thr/${suffix} one`;
  const openThread = `thr-open-${suffix}`;
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
  await sendTurn(client, threadsProject, failedThread, {
    name: "turn-one",
    input: "first question",
    output: "first answer",
    agoMs: 20_000,
  });
  await sendTurn(client, threadsProject, failedThread, {
    name: "turn-two",
    input: "second question",
    output: null,
    error: "the tool failed",
    agoMs: 10_000,
  });
  await sendTurn(client, threadsProject, openThread, {
    name: "turn-open",
    input: "still thinking",
    open: true,
    agoMs: 5000,
  });
  await client.awaitPendingTraceBatches();
  const project = await until(
    () => projectByName(endpoint, first.id, threadsProject),
    "the threads project is created",
  );
  const list = `${endpoint}/w/${first.id}/p/${project.id}/threads`;
  await until(async () => {
    const to = new Date(Date.now() + 60_000).toISOString();
    const from = new Date(Date.now() - 3_600_000).toISOString();
    const body = { time_range: { from, to } };
    const threads = await api(endpoint, `/projects/${project.id}/threads/query`, {
      workspaceId: first.id,
      body,
    });
    const failed = threads.items.find((item) => item.thread_id === failedThread);
    return threads.items.length === 2 && failed?.turn_count === 2 && failed?.error_count === 1;
  }, "the threads can be read");

  const focusRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const rowRing = (page) =>
    page.evaluate(() => {
      const row = document.activeElement.closest('[role="row"]');
      const style = getComputedStyle(row);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const focusedText = (page) => page.evaluate(() => document.activeElement?.textContent ?? "");
  const focusedHref = (page) =>
    page.evaluate(() => document.activeElement?.getAttribute?.("href") ?? "");
  const pressTabUntil = async (page, check, what) => {
    for (let presses = 0; presses < 80; presses += 1) {
      if (await check()) {
        return;
      }
      await page.keyboard.press("Tab");
    }
    assert.fail(`Tab did not reach ${what}`);
  };

  let added = 0;
  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme });
    await page.goto(list);
    const table = page.getByRole("table", { name: "Threads" });
    await table.getByRole("link").first().waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
    await assertNoSidewaysScroll(page);
    assert.equal(await table.getByRole("link").count(), 2);
    await shot(page, `threads-list-phone-${theme}`);

    // Tab reaches a thread's row link, with the ring on its row, and Enter opens it.
    const encoded = encodeURIComponent(failedThread);
    await pressTabUntil(
      page,
      async () => (await focusedHref(page)).endsWith(encoded),
      "the thread's row",
    );
    assert.equal(await rowRing(page), "solid 2px");
    await page.keyboard.press("Enter");
    await page.getByRole("heading", { level: 1, name: failedThread }).waitFor();
    assert.ok(page.url().endsWith(encoded), page.url());

    // The summary, the turns in start order, and the failure in the header.
    await page.getByText("1 turn failed").waitFor();
    await page.getByRole("heading", { name: "Turn 1" }).waitFor();
    await page.getByRole("heading", { name: "Turn 2" }).waitFor();
    const turnNames = await page
      .getByRole("list", { name: "Turns" })
      .getByRole("listitem")
      .allTextContents();
    assert.match(turnNames[0], /turn-one/);
    assert.match(turnNames[1], /turn-two/);
    assert.match(turnNames[1], /error/);
    await assertNoSidewaysScroll(page);

    // Add feedback by keyboard alone, and the keyboard returns to the button.
    await page.keyboard.press("Tab");
    await pressTabUntil(
      page,
      async () => (await focusedText(page)).trim() === "Add feedback",
      "Add feedback",
    );
    assert.equal(await focusRing(page), "solid 2px");
    await page.keyboard.press("Enter");
    await until(
      async () => (await page.evaluate(() => document.activeElement?.tagName)) === "INPUT",
      "the form takes the keyboard",
    );
    await page.keyboard.type(`helpful-${theme}`);
    await page.keyboard.press("Enter");
    added += 1;
    const feedback = page.getByRole("region", { name: "Feedback" });
    // It reads twice: as an entry, and in the summary above, which the add re-reads.
    await feedback.getByText(`helpful-${theme}`).nth(1).waitFor();
    assert.match(
      await feedback.getByRole("list").first().textContent(),
      new RegExp(`helpful-${theme}.*\\(1\\)`),
    );
    await until(
      async () => (await focusedText(page)).trim() === "Add feedback",
      "the keyboard returns to Add feedback",
    );
    assert.equal(await focusRing(page), "solid 2px");
    assert.equal(await feedback.getByRole("list").nth(1).getByRole("listitem").count(), added);
    await assertNoSidewaysScroll(page);
    await shot(page, `thread-phone-${theme}`);

    // The review queue action opens by keyboard and says there is nothing to pick from.
    await pressTabUntil(
      page,
      async () => (await focusedText(page)).trim() === "Add to review queue",
      "Add to review queue",
    );
    await page.keyboard.press("Enter");
    await page.getByText("This workspace has no review queues yet.").waitFor();
    await closePage(page);

    // An open turn reads running, and nothing is called finished.
    const open = await openPage(endpoint, { viewport: { width: 360, height: 740 }, colorScheme });
    await open.goto(`${list}/${encodeURIComponent(openThread)}`);
    await open.getByRole("heading", { name: "Turn 1" }).waitFor();
    const turn = await open
      .getByRole("list", { name: "Turns" })
      .getByRole("listitem")
      .first()
      .textContent();
    assert.match(turn, /running/);
    assert.match(turn, /No output yet/);
    assert.doesNotMatch(await open.locator("main").textContent(), /finished|completed/i);
    await assertNoSidewaysScroll(open);
    await closePage(open);
  }
});

test("Stats by keyboard alone at 360 px, in paper and night", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const list = await api(endpoint, "/runs/query", {
    workspaceId: first.id,
    body: {
      project_ids: [mainProjectId],
      time_range: {
        from: new Date(Date.now() - 3_600_000).toISOString(),
        to: new Date(Date.now() + 60_000).toISOString(),
      },
      root_only: true,
      limit: 1,
    },
  });
  const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
  await client.createFeedback(list.items[0].id, "ui-stats-helpful", { score: 1 });
  await until(async () => {
    const to = new Date(Date.now() + 60_000).toISOString();
    const from = new Date(Date.now() - 86_400_000).toISOString();
    const stats = await api(
      endpoint,
      `/projects/${mainProjectId}/stats?from=${from}&to=${to}&interval=1h`,
      { workspaceId: first.id },
    );
    return stats.totals.run_count === ALL_TRACES && stats.feedback_stats["ui-stats-helpful"]?.n > 0;
  }, "the stats can be read");

  const url = `${endpoint}/w/${first.id}/p/${mainProjectId}/stats`;
  const focusRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const pressTabUntil = async (page, check, what) => {
    for (let presses = 0; presses < 40; presses += 1) {
      if (await check()) {
        return;
      }
      await page.keyboard.press("Tab");
    }
    assert.fail(`Tab did not reach ${what}`);
  };

  for (const [theme, colorScheme, viewport] of [
    ["paper", "light", { width: 360, height: 740 }],
    ["night", "dark", { width: 360, height: 740 }],
  ]) {
    const page = await openPage(endpoint, { viewport, colorScheme });
    await page.goto(url);
    await page.getByRole("heading", { level: 1, name: "Stats" }).waitFor();
    await page.getByText("Runs", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);

    const main = page.locator("main");
    assert.match(await main.textContent(), new RegExp(`Runs${ALL_TRACES}`));
    assert.match(await main.textContent(), new RegExp(`Errors${FAILED_TRACES}`));
    assert.equal(await page.locator("figure").count(), 6);
    assert.equal(await page.getByRole("heading", { name: /Feedback on runs/ }).count(), 1);
    assert.match(
      await page.getByRole("table", { name: /Feedback on runs/ }).textContent(),
      /ui-stats-helpful/,
    );
    await assertNoSidewaysScroll(page);
    await shot(page, `stats-phone-${theme}`);
    await main.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    await shot(page, `stats-phone-bottom-${theme}`);
    await main.evaluate((node) => {
      node.scrollTop = 0;
    });

    // Keyboard alone: Tab reaches the chart reader, with the ring, and arrows read buckets.
    const slider = page.getByRole("slider", { name: "Read one interval" });
    await pressTabUntil(
      page,
      () => slider.evaluate((node) => node === document.activeElement),
      "the chart reader",
    );
    assert.equal(await focusRing(page), "solid 2px");
    // The chart the reader lands on is clear of the sticky figures above it.
    const figuresBottom = await page
      .getByText("Point at a chart")
      .locator("..")
      .evaluate((node) => node.getBoundingClientRect().bottom);
    const chartTop = await page
      .locator("figure")
      .first()
      .evaluate((node) => node.getBoundingClientRect().top);
    assert.ok(chartTop >= figuresBottom - 1, `${chartTop} is under ${figuresBottom}`);
    await page.keyboard.press("Home");
    const start = await slider.getAttribute("aria-valuetext");
    assert.match(start, /runs \d+/);
    // Reading along the charts never moves them: the figures band keeps one height.
    const band = page
      .getByText("first token", { exact: true })
      .locator("xpath=ancestor::dl/parent::div");
    const heights = new Set();
    const buckets = Number(await slider.getAttribute("max")) + 1;
    for (let step = 0; step < buckets; step += 1) {
      heights.add(await band.evaluate((node) => Math.round(node.getBoundingClientRect().height)));
      await page.keyboard.press("ArrowRight");
    }
    assert.equal(heights.size, 1, `the reader band changed height: ${[...heights]}`);
    await page.keyboard.press("End");
    const end = await slider.getAttribute("aria-valuetext");
    assert.notEqual(end, start);
    assert.match(end, /runs \d+/);
    // The figures stay on screen: they sit above the charts, which the slider scrolls to.
    const figures = await page.getByText("first token", { exact: true }).boundingBox();
    assert.ok(figures.y >= 0 && figures.y + figures.height <= 740, JSON.stringify(figures));
    await shot(page, `stats-reading-phone-${theme}`);

    await pressTabUntil(
      page,
      () =>
        page
          .getByRole("group", { name: /Feedback on runs in this range, scrollable/ })
          .evaluate((node) => node === document.activeElement),
      "the scrollable feedback table",
    );
    assert.equal(await focusRing(page), "solid 2px");

    await page.evaluate(() => document.querySelector("main h1")?.focus());
    await page.getByRole("button", { name: "Root runs only" }).focus();
    await page.keyboard.press("Enter");
    await until(
      async () =>
        (await page.getByRole("button", { name: "Root runs only" }).getAttribute("aria-pressed")) ===
        "false",
      "the toggle turns off",
    );
    await closePage(page);
  }

  // Desktop, both themes: the page, with a pointer reading one bucket.
  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { colorScheme });
    await page.goto(`${url}?range=1h`);
    await page.getByText("Runs", { exact: true }).waitFor();
    const slider = page.getByRole("slider", { name: "Read one interval" });
    const box = await slider.boundingBox();
    await page.mouse.move(box.x + box.width * 0.5, box.y + 40);
    await until(
      async () => /runs \d+/.test((await slider.getAttribute("aria-valuetext")) ?? ""),
      "a pointer reads a bucket",
    );
    // A click reads the bucket under the pointer, not the neighbour the native slider picks.
    const count = Number(await slider.getAttribute("max")) + 1;
    const wanted = Math.floor(count * 0.75);
    await page.mouse.click(box.x + box.width * ((wanted + 0.05) / count), box.y + 40);
    assert.equal(await slider.inputValue(), String(wanted));
    await shot(page, `stats-desktop-${theme}`);
    await closePage(page);
  }
});

test("Feedback by keyboard alone at 360 px, in paper and night", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const name = `ui-feedback-${suffix}`;
  const client = new Client({
    apiUrl: `${endpoint}/langsmith`,
    apiKey: undefined,
  });
  await sendTrace(client, name, {
    name: "fb-trace",
    tokens: 10,
    agoMs: 5000,
    latencyMs: 100,
  });
  await client.awaitPendingTraceBatches();
  const project = await until(
    () => projectByName(endpoint, first.id, name),
    "the feedback project is created",
  );
  const to = new Date(Date.now() + 60_000).toISOString();
  const from = new Date(Date.now() - 3_600_000).toISOString();
  const run = await until(async () => {
    const page = await api(endpoint, "/runs/query", {
      workspaceId: first.id,
      body: {
        project_ids: [project.id],
        time_range: { from, to },
        root_only: true,
        limit: 10,
      },
    });
    return page.items[0];
  }, "the run can be read");
  const send = async (body) => {
    const response = await fetch(`${endpoint}/api/v1/feedback`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify({ source_type: "api", ...body }),
    });
    assert.equal(response.status, 201, await response.clone().text());
    return response.json();
  };
  const onRun = { run_id: run.id, trace_id: run.trace_id };
  await fetch(`${endpoint}/api/v1/feedback-configs/verdict-${suffix}`, {
    method: "PUT",
    headers: {
      "content-type": "application/json",
      "x-workspace-id": first.id,
    },
    body: JSON.stringify({
      config: {
        type: "categorical",
        categories: [
          { value: 0, label: "bad" },
          { value: 1, label: "good" },
        ],
      },
    }),
  }).then((response) => assert.equal(response.status, 200));
  // Feedback may name a run that is not stored yet: its row must read like any other.
  await send({
    run_id: "00000000-0000-4000-8000-00000000dead",
    project_id: project.id,
    key: "not-stored-yet",
    score: 1,
  });
  await send({
    ...onRun,
    key: "evaluation",
    score: 0.4,
    value: { detail: { nested: true } },
  });
  await send({
    ...onRun,
    key: `judge-${suffix}`,
    source_type: "model",
    extra: { error: true },
    comment: "the judge timed out",
  });

  const focused = (page) =>
    page.evaluate(() => {
      const element = document.activeElement;
      return {
        text: element?.textContent?.trim() ?? "",
        label: element?.getAttribute?.("aria-label") ?? "",
        tag: element?.tagName ?? "",
      };
    });
  const focusRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement);
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  // A row's opener hands its ring to the row; any other link in the row keeps its own.
  const rowRing = (page) =>
    page.evaluate(() => {
      const style = getComputedStyle(document.activeElement.closest('[role="row"]'));
      return `${style.outlineStyle} ${style.outlineWidth}`;
    });
  const pressUntil = async (page, key, check, what) => {
    for (let presses = 0; presses < 80; presses += 1) {
      if (await check(await focused(page))) {
        return;
      }
      await page.keyboard.press(key);
    }
    assert.fail(`${key} did not reach ${what}`);
  };
  const entries = async () =>
    (
      await api(endpoint, `/feedback?project_id=${project.id}&limit=100`, {
        workspaceId: first.id,
      })
    ).items;

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const target = await send({
      ...onRun,
      key: `review-${theme}`,
      score: 0.5,
      comment: "first thought",
    });
    // Stored before its key's config got a bound: an edit of the comment alone must still land.
    const stray = await send({
      ...onRun,
      key: `limit-${theme}-${suffix}`,
      score: 9,
      comment: "stored before the bound",
    });
    await fetch(`${endpoint}/api/v1/feedback-configs/limit-${theme}-${suffix}`, {
      method: "PUT",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify({ config: { type: "continuous", min: 0, max: 5 } }),
    }).then((response) => assert.equal(response.status, 200));
    const page = await openPage(endpoint, {
      viewport: { width: 360, height: 740 },
      colorScheme,
    });
    await page.goto(`${endpoint}/w/${first.id}/p/${project.id}/feedback`);
    const table = page.getByRole("table", { name: "Feedback" });
    await table.getByRole("button", { name: `Open review-${theme}, api` }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
    await assertNoSidewaysScroll(page);
    assert.match(await table.textContent(), /not-stored-yet/);
    await shot(page, `feedback-phone-${theme}`);

    // An error entry says so in a word, and any value of a row opens it.
    const failedRow = table.getByRole("row").filter({ hasText: `judge-${suffix}` });
    assert.equal(await failedRow.getByText("error", { exact: true }).isVisible(), true);
    await table.getByRole("button", { name: `Open judge-${suffix}, model, error` }).waitFor();
    await failedRow.getByText("the judge timed out").click();
    const fromValue = page.getByRole("complementary", { name: "Feedback entry" });
    await fromValue.waitFor();
    await fromValue.getByRole("button", { name: "Close" }).click();
    await until(async () => (await fromValue.count()) === 0, "the panel closes");
    await page.reload();
    await table.getByRole("button", { name: `Open review-${theme}, api` }).waitFor();

    // Add by keyboard alone, on a key with categories: the server takes the score it chose.
    await pressUntil(page, "Tab", (now) => now.text === "Add feedback", "Add feedback");
    assert.equal(await focusRing(page), "solid 2px");
    await page.keyboard.press("Enter");
    await until(async () => (await focused(page)).tag === "INPUT", "the form takes the keyboard");
    await page.keyboard.type(`verdict-${suffix}`);
    await page.getByLabel("Score").waitFor();
    await page.keyboard.press("Tab");
    // Its first letter picks "bad" on every system; an arrow opens the list on macOS.
    await page.keyboard.press("b");
    await page.keyboard.press("Tab");
    await page.keyboard.type(`kept-${theme}`);
    await page.keyboard.press("Enter");
    await until(
      async () => (await focused(page)).text === "Add feedback",
      "the keyboard returns to Add feedback",
    );
    await assertNoSidewaysScroll(page);
    await until(
      async () =>
        (await entries()).some(
          (item) =>
            item.comment === `kept-${theme}` && item.score === 0 && item.source_type === "app",
        ),
      "the categorical entry is stored with its score",
    );

    // A key with no config is free text, sent as the value.
    await page.keyboard.press("Enter");
    await until(async () => (await focused(page)).tag === "INPUT", "the form takes the keyboard");
    await page.keyboard.type(`note-${theme}`);
    await page.keyboard.press("Tab");
    await page.keyboard.type("in plain words");
    await page.keyboard.press("Enter");
    await until(
      async () =>
        (await entries()).some(
          (item) => item.key === `note-${theme}` && item.value === "in plain words",
        ),
      "the free-text entry is stored as a value",
    );
    await until(
      async () => (await focused(page)).text === "Add feedback",
      "the keyboard returns to Add feedback again",
    );

    // A field the server refuses is marked for the eye and tied to its message, and the
    // button that was pressed is still on screen, however far the message moved it.
    await page.keyboard.press("Enter");
    await until(async () => (await focused(page)).tag === "INPUT", "the form takes the keyboard");
    await page.keyboard.type("k".repeat(257));
    await pressUntil(
      page,
      "Tab",
      (now) => now.tag === "BUTTON" && now.text === "Add feedback",
      "the form's submit button",
    );
    await page.keyboard.press("Enter");
    const adding = page.getByRole("complementary", { name: "Add feedback" });
    await adding.getByRole("alert").waitFor();
    const refusedKey = await adding.getByLabel(/^Key/).evaluate((field) => ({
      invalid: field.getAttribute("aria-invalid"),
      message: document
        .getElementById(field.getAttribute("aria-describedby"))
        ?.getAttribute("role"),
      width: getComputedStyle(field).borderTopWidth,
    }));
    assert.deepEqual(refusedKey, { invalid: "true", message: "alert", width: "2px" });
    assert.equal(
      await adding
        .getByLabel("Comment")
        .evaluate((field) => getComputedStyle(field).borderTopWidth),
      "1px",
    );
    const submit = await page.evaluate(() => {
      const box = document.activeElement.getBoundingClientRect();
      return { top: box.top, bottom: box.bottom, height: window.innerHeight };
    });
    // Scrolling lands on fractions of a pixel: one is the rounding, and the button is on screen.
    assert.ok(submit.top >= 0 && submit.bottom <= submit.height + 1, JSON.stringify(submit));
    await assertNoSidewaysScroll(page);
    await adding.getByRole("button", { name: "Cancel" }).click();

    // Open the row by keyboard: the panel takes the keyboard, below the table at this width.
    await page.reload();
    await table.getByRole("button", { name: `Open review-${theme}, api` }).waitFor();
    await pressUntil(
      page,
      "Tab",
      (now) => now.label === `Open review-${theme}, api`,
      "the row's button",
    );
    assert.equal(await rowRing(page), "solid 2px");
    await page.keyboard.press("Enter");
    const panel = page.getByRole("complementary", { name: "Feedback entry" });
    await panel.waitFor();
    await until(async () => (await focused(page)).text === "Entry", "the panel takes the keyboard");
    await assertNoSidewaysScroll(page);
    await shot(page, `feedback-entry-phone-${theme}`);

    // Edit by keyboard, against the real merge patch.
    await pressUntil(page, "Tab", (now) => now.text === "Edit", "Edit");
    await page.keyboard.press("Enter");
    await until(async () => (await focused(page)).tag === "INPUT", "the edit form opens");
    await pressUntil(page, "Tab", (now) => now.tag === "INPUT" && now.label === "", "a field");
    await page.getByLabel("Comment").fill("second thought");
    await page.getByLabel("Comment").press("Enter");
    await until(
      async () =>
        (
          await api(endpoint, `/feedback/${target.id}`, {
            workspaceId: first.id,
          })
        ).comment === "second thought",
      "the correction is stored",
    );
    await until(async () => (await focused(page)).text === "Edit", "the keyboard returns to Edit");

    // Delete asks first, with the keyboard on the safe answer.
    await pressUntil(page, "Tab", (now) => now.text === "Delete", "Delete");
    await page.keyboard.press("Enter");
    await until(async () => (await focused(page)).text === "Keep it", "the safe answer has focus");
    await page.keyboard.press("Shift+Tab");
    assert.equal((await focused(page)).text, "Delete");
    await page.keyboard.press("Enter");
    await until(async () => {
      const response = await fetch(`${endpoint}/api/v1/feedback/${target.id}`, {
        headers: { "x-workspace-id": first.id },
      });
      return response.status === 404;
    }, "the entry is deleted");
    await until(
      async () => (await panel.count()) === 0 && (await focused(page)).tag !== "BODY",
      "the keyboard stays on the page",
    );
    await assertNoSidewaysScroll(page);

    // A Target link is that cell's only: its ring is its own, and the row draws none.
    await page.reload();
    await table.getByRole("link", { name: /^run / }).first().waitFor();
    await pressUntil(
      page,
      "Tab",
      (now) => now.text.startsWith("run ") && now.tag === "A",
      "a Target link",
    );
    assert.equal(await focusRing(page), "solid 2px");
    assert.equal((await rowRing(page)).split(" ")[0], "none");
    await closePage(page);

    // Beside the list when there is room, with JSON still collapsed.
    const desktop = await openPage(endpoint, { colorScheme });
    await desktop.goto(`${endpoint}/w/${first.id}/p/${project.id}/feedback?key=evaluation`);
    await desktop.getByRole("button", { name: "Open evaluation, api" }).click();
    const beside = desktop.getByRole("complementary", {
      name: "Feedback entry",
    });
    await beside.getByText("Value").waitFor();
    assert.equal(await beside.locator("details").first().getAttribute("open"), null);
    await assertNoSidewaysScroll(desktop);
    await shot(desktop, `feedback-desktop-${theme}`);

    // The open row says so on its button, which assistive technology reads, not only its tint.
    assert.equal(
      await desktop
        .getByRole("button", { name: "Open evaluation, api" })
        .getAttribute("aria-current"),
      "true",
    );

    // The comment of an entry whose stored score has left the bounds can still be corrected.
    await desktop.goto(
      `${endpoint}/w/${first.id}/p/${project.id}/feedback?key=limit-${theme}-${suffix}`,
    );
    await desktop.getByRole("button", { name: `Open limit-${theme}-${suffix}, api` }).click();
    const strayPanel = desktop.getByRole("complementary", { name: "Feedback entry" });
    await strayPanel.getByRole("button", { name: "Edit" }).click();
    await strayPanel.getByLabel("Comment").fill("still corrected");
    await strayPanel.getByLabel("Comment").press("Enter");
    await until(
      async () =>
        (await api(endpoint, `/feedback/${stray.id}`, { workspaceId: first.id })).comment ===
        "still corrected",
      "a comment-only edit reaches the server",
    );
    await closePage(desktop);
  }
});

test(
  "a request elsewhere, a blocked script and a thrown error each fail a page",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const open = async () => {
      const page = await openPage(endpoint);
      await page.goto(`${endpoint}/w/${first.id}/projects`);
      await page.getByRole("table", { name: "Projects" }).waitFor();
      return page;
    };

    // The policy stops a fetch before it is a request, so this one leaves by navigation.
    const elsewhere = await open();
    await elsewhere.route("http://elsewhere.invalid/**", (route) =>
      route.fulfill({ body: "<p>x</p>" }),
    );
    await elsewhere.evaluate(() => window.location.assign("http://elsewhere.invalid/page"));
    await elsewhere.waitForURL("http://elsewhere.invalid/page");
    await assert.rejects(
      closePage(elsewhere),
      /request to another origin: http:\/\/elsewhere\.invalid/,
    );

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
  },
);

/** The trace the walk reads: open, with a step that failed inside a step still running. */
async function sendNestedTrace(client, project) {
  const startedAt = Date.now() - 30_000;
  const step = async (parent, name, runType, offsetMs, inputs) => {
    const run = parent.createChild({
      name,
      run_type: runType,
      inputs,
      start_time: startedAt + offsetMs,
    });
    await run.postRun();
    return run;
  };
  const finish = async (run, offsetMs, outputs, error) => {
    await run.end(outputs, error, startedAt + offsetMs);
    await run.patchRun();
  };
  const root = new RunTree({
    name: "agent-run",
    run_type: "chain",
    project_name: project,
    client,
    tracingEnabled: true,
    inputs: { question: "plan the walk" },
    start_time: startedAt,
  });
  await root.postRun();
  const plan = await step(root, "plan", "llm", 100, { prompt: "two steps please" });
  await finish(plan, 400, {
    answer: "fetch, then parse",
    usage_metadata: { input_tokens: 21, output_tokens: 7, total_tokens: 28 },
  });
  const tools = await step(root, "tool-loop", "chain", 500, { tools: ["fetch", "parse"] });
  const fetched = await step(tools, "fetch-doc", "tool", 600, { url: "doc-1" });
  await finish(fetched, 900, { bytes: 2048 });
  const parsed = await step(tools, "parse-doc", "tool", 1000, { page: 3 });
  await finish(parsed, 1500, undefined, "the parser gave up on page 3");
  return { traceId: root.trace_id, runId: plan.id };
}

test(
  "every screen from a real trace, in paper and night, wide and at 360 px",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const project = `ui-walk-${suffix}`;
    const threadId = `walk-thread-${suffix}`;
    const client = new Client({ apiUrl: `${endpoint}/langsmith`, apiKey: undefined });
    const { traceId, runId } = await sendNestedTrace(client, project);
    await sendTurn(client, project, threadId, {
      name: "turn-first",
      input: "where do we start",
      output: "at the list",
      agoMs: 20_000,
    });
    await sendTurn(client, project, threadId, {
      name: "turn-second",
      input: "and then",
      output: "the tree",
      agoMs: 10_000,
    });
    await client.awaitPendingTraceBatches();

    const projectRow = await until(
      () => projectByName(endpoint, first.id, project),
      "the walk's project is created",
    );
    const traceRead = `/traces/${traceId}`;
    await until(async () => {
      const tree = await api(endpoint, traceRead, { workspaceId: first.id });
      const failed = tree.runs.find((run) => run.name === "parse-doc");
      return tree.runs.length === 5 && failed?.status === "error";
    }, "the nested trace can be read");
    // After the run is stored: an entry filed before it has no trace to be listed under.
    await client.createFeedback(runId, "sdk-verdict", { score: 1, comment: "sent by the SDK" });
    await until(async () => {
      const page = await api(endpoint, `/feedback?project_id=${projectRow.id}&limit=10`, {
        workspaceId: first.id,
      });
      return page.items.some((item) => item.key === "sdk-verdict");
    }, "the SDK's feedback can be read");

    const projectUrl = `${endpoint}/w/${first.id}/p/${projectRow.id}`;
    const pictured = async (page, screen, tag, wide) => {
      if (!wide) {
        await assertNoSidewaysScroll(page);
      }
      await page.evaluate(() => document.fonts.ready);
      await shot(page, `${screen}-${tag}`);
    };

    for (const [theme, colorScheme] of [
      ["paper", "light"],
      ["night", "dark"],
    ]) {
      for (const [width, viewport] of [
        ["wide", { width: 1360, height: 860 }],
        ["phone", { width: 360, height: 740 }],
      ]) {
        const wide = width === "wide";
        const tag = `${theme}-${width}`;
        const page = await openPage(endpoint, { viewport, colorScheme });
        const nav = async (name) => {
          if (!wide) {
            await page.getByRole("button", { name: "Menu" }).click();
          }
          await page.getByRole("link", { name, exact: true }).click();
        };

        // The list, with the open trace reading running, and the trace opened from it.
        await page.goto(`${projectUrl}/traces`);
        await traces(page).waitFor();
        assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), theme);
        const listed = await rowNamed(page, "agent-run").getByRole("cell").allTextContents();
        assert.equal(listed[0], "agent-run");
        assert.equal(listed[1], "running 1 failed");
        await pictured(page, "traces", tag, wide);
        await openTraceRow(page, "agent-run");
        assert.match(await page.locator("main header").textContent(), /1 step failed/);

        // The tree: depth from the parents, a word for what is running and what failed.
        const levels = {};
        for (const name of ["agent-run", "plan", "tool-loop", "fetch-doc", "parse-doc"]) {
          levels[name] = await stepNamed(page, name).getAttribute("aria-level");
        }
        assert.deepEqual(levels, {
          "agent-run": "1",
          plan: "2",
          "tool-loop": "2",
          "fetch-doc": "3",
          "parse-doc": "3",
        });
        assert.match(await stepNamed(page, "tool-loop").textContent(), /running/);
        assert.match(await stepNamed(page, "agent-run").textContent(), /running/);
        assert.match(await stepNamed(page, "parse-doc").textContent(), /error/);
        assert.doesNotMatch(await stepNamed(page, "plan").textContent(), /error|running/);

        // A failed step is where the trace opens, and it says what failed.
        const panel = detailPanel(page);
        await panel.getByRole("heading", { level: 2, name: "parse-doc" }).waitFor();
        await panel.getByText("the parser gave up on page 3").waitFor();
        await panel.getByRole("group", { name: "Input" }).filter({ hasText: "page" }).waitFor();
        await pictured(page, "trace-failed-step", tag, wide);

        // The waterfall: bars in the order things started, the failed one in accent, and a
        // running one reaching the last read.
        const bars = await stepsGrid(page).evaluate((grid) =>
          [...grid.querySelectorAll("[data-step]")].map((row) => {
            const bar = row.querySelector("[aria-hidden] > span:only-child");
            const within = bar.parentElement.getBoundingClientRect();
            const box = bar.getBoundingClientRect();
            return {
              name: row.querySelector("a").textContent,
              left: (box.left - within.left) / within.width,
              right: (box.right - within.left) / within.width,
              colour: getComputedStyle(bar).backgroundColor,
            };
          }),
        );
        assert.deepEqual(
          bars.map((bar) => bar.name),
          ["agent-run", "plan", "tool-loop", "fetch-doc", "parse-doc"],
        );
        assert.ok(bars[0].left < 0.01, `the root starts the axis: ${bars[0].left}`);
        for (let index = 1; index < bars.length; index += 1) {
          assert.ok(bars[index].left >= bars[index - 1].left, `${bars[index].name} starts later`);
        }
        for (const running of [bars[0], bars[2]]) {
          assert.ok(running.right > 0.98, `${running.name} runs on: ${running.right}`);
        }
        // The two values of `accent` in docs/ui.md section 2.2.
        const accent = theme === "paper" ? "rgb(179, 38, 30)" : "rgb(255, 154, 138)";
        const accented = bars.filter((bar) => bar.colour === accent).map((bar) => bar.name);
        assert.deepEqual(accented, ["parse-doc"]);
        assert.equal(
          (await stepsGrid(page).getByRole("columnheader").nth(1).locator("span").count()) === 5,
          true,
          "the axis has five ticks",
        );

        // A click on a bar moves the step, and the keyboard moves through the rows.
        const planBar = stepNamed(page, "plan").getByRole("gridcell").nth(1);
        await planBar.click();
        await panel.getByRole("heading", { level: 2, name: "plan" }).waitFor();
        await until(async () => /[?&]step=/.test(page.url()), "the URL names the step");
        await panel
          .getByRole("group", { name: "Output" })
          .filter({ hasText: "fetch, then parse" })
          .waitFor();
        await stepNamed(page, "plan").focus();
        await page.keyboard.press("ArrowDown");
        await page.keyboard.press("ArrowDown");
        await page.keyboard.press("Enter");
        await panel.getByRole("heading", { level: 2, name: "fetch-doc" }).waitFor();
        await page.keyboard.press("ArrowUp");
        await page.keyboard.press("Enter");
        await panel.getByRole("heading", { level: 2, name: "tool-loop" }).waitFor();
        await panel.getByText("No output yet").waitFor();
        await panel.getByText(/Last event/).waitFor();
        await pictured(page, "trace-running-step", tag, wide);

        // Add and edit feedback on a step, against the real API.
        await stepNamed(page, "plan").getByRole("gridcell").nth(1).click();
        await panel.getByRole("heading", { level: 2, name: "plan" }).waitFor();
        await panel.getByText("sent by the SDK").waitFor();
        const key = `walk-${tag}`;
        await panel.getByRole("button", { name: "Add feedback" }).click();
        await panel.getByLabel(/^Key/).fill(key);
        await panel.getByLabel("Value").fill("clear enough");
        await panel.getByLabel("Comment").fill("first reading");
        await panel.getByLabel("Comment").press("Enter");
        const entry = panel.getByRole("listitem").filter({ hasText: key });
        await entry.waitFor();
        await entry.getByText("first reading").waitFor();
        await panel.getByRole("button", { name: "Add feedback" }).waitFor();
        await entry.getByRole("button", { name: "Edit" }).click();
        await panel.getByLabel("Comment").fill("second reading");
        await pictured(page, "trace-step-edit", tag, wide);
        await panel.getByLabel("Comment").press("Enter");
        await entry.getByText("second reading").waitFor();
        await until(async () => {
          const read = await api(endpoint, `/feedback?project_id=${projectRow.id}&limit=100`, {
            workspaceId: first.id,
          });
          const stored = read.items.find((item) => item.key === key);
          return stored?.comment === "second reading" && stored?.value === "clear enough";
        }, "the edited comment is stored");
        await pictured(page, "trace-step-feedback", tag, wide);

        // Thread, Stats and Feedback, reached the way a reader reaches them.
        await page.getByRole("link", { name: "All traces" }).click();
        await traces(page).waitFor();
        await nav("Threads");
        const threads = page.getByRole("table", { name: "Threads" });
        await threads.getByRole("link", { name: threadId }).waitFor();
        await pictured(page, "threads", tag, wide);
        await threads.getByRole("link", { name: threadId }).click();
        await page.getByRole("heading", { level: 1, name: threadId }).waitFor();
        await page.getByRole("heading", { name: "Turn 2" }).waitFor();
        await pictured(page, "thread", tag, wide);

        await nav("Stats");
        await page.getByRole("heading", { level: 1, name: "Stats" }).waitFor();
        await page.getByText("Runs", { exact: true }).waitFor();
        assert.equal(await page.locator("figure").count(), 6);
        await pictured(page, "stats", tag, wide);

        await nav("Feedback");
        const feedbackTable = page.getByRole("table", { name: "Feedback" });
        await feedbackTable.getByRole("row").filter({ hasText: "sdk-verdict" }).waitFor();
        await feedbackTable.getByRole("row").filter({ hasText: key }).waitFor();
        await pictured(page, "feedback", tag, wide);

        // A new project, and the traces page of a project with none.
        await page.goto(`${endpoint}/w/${first.id}/projects`);
        const projects = page.getByRole("table", { name: "Projects" });
        await projects.getByRole("link", { name: project }).waitFor();
        await pictured(page, "projects", tag, wide);
        const created = `made-${tag}-${suffix}`;
        await page.getByRole("button", { name: "New project" }).click();
        await page.locator('input[name="name"]').fill(created);
        await pictured(page, "projects-new", tag, wide);
        await page.getByRole("button", { name: "Create project" }).click();
        await projects.getByRole("link", { name: created, exact: true }).click();
        await page.getByText("No traces yet").waitFor();
        await pictured(page, "traces-empty", tag, wide);

        await nav("Settings");
        await page.getByRole("button", { name: "Light", exact: true }).waitFor();
        await pictured(page, "settings", tag, wide);

        await page.goto(`${endpoint}/w/${first.id}/traces/${randomUUID()}`);
        await page.getByText("Not found in this workspace").waitFor();
        await pictured(page, "trace-not-found", tag, wide);
        await closePage(page);

        const signIn = await openPage(authEndpoint, { viewport, colorScheme });
        await signIn.goto(`${authEndpoint}/`);
        await signIn.getByRole("heading", { name: "Sign in" }).waitFor();
        await pictured(signIn, "sign-in", tag, wide);
        await closePage(signIn);
      }
    }
  },
);

// The shell's root does not scroll: `main` does, and an open dialog scrolls by itself.
const noSidewaysScroll = (page) =>
  page.evaluate(() =>
    [document.querySelector("main"), ...document.querySelectorAll("dialog[open]")].every(
      (element) => element.scrollWidth <= element.clientWidth,
    ),
  );

const examples = (page) => page.getByRole("table", { name: "Examples" });
const reading = (page) => page.locator("main output").first();

async function readingSays(page, text) {
  await until(async () => (await reading(page).textContent())?.includes(text), `reading: ${text}`);
}

test(
  "a dataset takes examples as typed, each write is a version, an older one is read-only",
  { skip },
  async () => {
    const page = await openPage(endpoint);
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const name = `golden-${suffix}`;

    await page.goto(`${endpoint}/w/${first.id}/datasets`);
    await page.getByRole("button", { name: "Create dataset" }).first().click();
    const create = page.getByRole("dialog", { name: "Create dataset" });
    await create.getByLabel("Name").fill(name);
    await create.getByRole("button", { name: "Create dataset" }).click();
    await page.getByText("No examples yet").waitFor();

    // A taken name is refused where it was typed.
    await page.goto(`${endpoint}/w/${first.id}/datasets`);
    await page.getByRole("link", { name, exact: true }).waitFor();
    await page.getByRole("button", { name: "Create dataset" }).first().click();
    const again = page.getByRole("dialog", { name: "Create dataset" });
    await again.getByLabel("Name").fill(name);
    await again.getByRole("button", { name: "Create dataset" }).click();
    await again.getByText("a dataset of the workspace has this name").waitFor();
    await again.getByRole("button", { name: "Cancel" }).click();
    await page.getByRole("link", { name, exact: true }).click();

    await page.getByRole("button", { name: "Add examples" }).first().click();
    const add = page.getByRole("dialog", { name: "Add examples" });
    await add
      .getByLabel("Examples", { exact: true })
      .fill(
        [
          '{"inputs":{"id":12345678901234567890},"outputs":{"total":1.10},"splits":["hard"]}',
          '{"inputs":{"question":"two"},"splits":["base"]}',
          '{"inputs":{"question":"three"}}',
        ].join("\n"),
      );
    await add.getByText("This adds 3 examples and makes 1 new version.").waitFor();
    await add.getByRole("button", { name: "Add examples" }).click();
    await readingSays(page, "version 1");
    await examples(page).getByRole("row").filter({ hasText: "12345678901234567890" }).waitFor();
    assert.ok(await noSidewaysScroll(page), "no sideways scroll at 1360 px");

    // A split filter reads only its examples.
    await page.getByRole("button", { name: "hard", exact: true }).click();
    await until(
      async () => (await examples(page).getByRole("row").count()) === 2,
      "the split leaves the one example and the head",
    );
    await page.getByRole("button", { name: "hard", exact: true }).click();

    // The example keeps its digits, and an edit makes a new version.
    await examples(page).getByRole("row").filter({ hasText: "12345678901234567890" }).getByRole("link").click();
    await page.getByRole("region", { name: "Inputs", exact: true }).getByText("12345678901234567890").waitFor();
    await page.getByRole("region", { name: "Outputs", exact: true }).getByText("1.10").waitFor();
    await page.getByRole("button", { name: "Edit example" }).click();
    const edit = page.getByRole("dialog", { name: "Edit example" });
    assert.match(await edit.getByLabel("Inputs").inputValue(), /12345678901234567890/);
    await edit.getByLabel("Metadata").fill('{"edited": true}');
    await edit.getByRole("button", { name: "Save as new version" }).click();
    await page.getByText("Saved as version 2.").waitFor();

    // Versions: the older one is read-only, and a tag names it.
    await page.getByRole("link", { name: "Back to the dataset" }).click();
    await readingSays(page, "version 2");
    await page.getByRole("button", { name: "Versions", exact: true }).click();
    const panel = page.getByRole("region", { name: "Versions" });
    await panel.getByLabel("Tag", { exact: true }).fill("baseline");
    await panel.getByLabel("Version", { exact: true }).fill("1");
    await panel.getByRole("button", { name: "Add tag" }).click();
    await panel.getByRole("row", { name: /Version 1/ }).getByText("baseline").waitFor();

    await panel.getByLabel("Tag", { exact: true }).fill("latest");
    await panel.getByRole("button", { name: "Add tag" }).click();
    await panel.getByText(/reserved/).waitFor();

    // An error under one field leaves the fields and the button in line.
    const tops = [];
    for (const control of [
      panel.getByLabel("Tag", { exact: true }),
      panel.getByLabel("Version", { exact: true }),
      panel.getByRole("button", { name: "Add tag" }),
    ]) {
      tops.push(Math.round((await control.boundingBox()).y));
    }
    assert.deepEqual(tops, [tops[0], tops[0], tops[0]], "the add tag row stays in line");

    await panel.getByRole("row", { name: /Version 1/ }).getByRole("link").click();
    await readingSays(page, "an older version, read-only");
    assert.equal(await page.getByRole("button", { name: "Add examples" }).count(), 0);
    await page.getByRole("link", { name: "Read the latest (version 2)" }).click();
    await readingSays(page, "the latest");

    await page.goto(`${endpoint}/w/${first.id}/datasets`);
    await page.getByRole("link", { name, exact: true }).click();
    const datasetUrl = page.url().split("?")[0];
    await page.goto(`${datasetUrl}?tag=baseline`);
    await readingSays(page, "tag baseline");
    await page.goto(`${datasetUrl}?tag=gone`);
    await page.getByText("Not found in this workspace").waitFor();
    await page.getByRole("link", { name: /Read the latest/ }).click();
    await readingSays(page, "the latest");

    // A delete makes a version, and the dataset can go.
    await examples(page).getByRole("row").filter({ hasText: "three" }).getByRole("link").click();
    await page.getByRole("button", { name: "Delete example" }).click();
    await page.getByRole("dialog", { name: "Delete example" }).getByRole("button", { name: "Delete example" }).click();
    await readingSays(page, "version 3");
    assert.equal(await examples(page).getByRole("row").filter({ hasText: "three" }).count(), 0);

    await page.getByRole("button", { name: "Details", exact: true }).click();
    await page.getByRole("button", { name: "Delete dataset" }).click();
    await page.getByRole("dialog", { name: "Delete dataset" }).getByRole("button", { name: "Delete dataset" }).click();
    await page.getByRole("heading", { name: "Datasets", exact: true }).waitFor();
    assert.equal(await page.getByRole("link", { name, exact: true }).count(), 0);

    await closePage(page);
  },
);

test("the datasets screens hold at phone width, by keyboard, in both themes", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const created = await fetch(`${endpoint}/api/v1/datasets`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({ name: `phone-${suffix}`, description: "x".repeat(300) }),
  });
  assert.equal(created.status, 201);
  const dataset = await created.json();
  const written = await fetch(`${endpoint}/api/v1/datasets/${dataset.id}/examples`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({
      examples: [{ inputs: { text: "y".repeat(2000) }, outputs: { a: 1 }, splits: ["base"] }],
    }),
  });
  assert.equal(written.status, 201);

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
    await page.goto(`${endpoint}/w/${first.id}/datasets/${dataset.id}`);
    await examples(page).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the dataset`);
    await shot(page, `datasets-${theme}-360`);

    // The dialog fits the phone and is worked by keyboard: the focus ring shows.
    await page.getByRole("button", { name: "Add examples" }).first().focus();
    await page.keyboard.press("Enter");
    const add = page.getByRole("dialog", { name: "Add examples" });
    await add.waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll with the dialog open`);
    await page.keyboard.press("Tab");
    const ring = await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle);
    assert.equal(ring, "solid", `${theme}: the focus ring shows`);
    await shot(page, `datasets-add-${theme}-360`);
    await page.keyboard.press("Escape");
    await until(() => page.evaluate(() => !document.querySelector("dialog[open]")), "the dialog closes");

    await page.getByRole("button", { name: "Versions", exact: true }).click();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on versions`);

    await examples(page).getByRole("row").nth(1).getByRole("link").click();
    await page.getByRole("region", { name: "Inputs", exact: true }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on an example`);
    await shot(page, `example-${theme}-360`);
    await page.getByRole("button", { name: "Edit example" }).click();
    await page.getByRole("dialog", { name: "Edit example" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the edit form`);
    await closePage(page);
  }

  // Long unbroken names, tags that do not fit a row, and what goes away when pressed.
  const longName = `long_${suffix}_${"unbroken_name_".repeat(7)}`;
  const longSplit = `split_${"s".repeat(60)}`;
  const longTag = `tag_${"t".repeat(90)}`;
  const longCreated = await fetch(`${endpoint}/api/v1/datasets`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({ name: longName }),
  });
  assert.equal(longCreated.status, 201);
  const long = await longCreated.json();
  const longWritten = await fetch(`${endpoint}/api/v1/datasets/${long.id}/examples`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({ examples: [{ inputs: { a: 1 }, splits: [longSplit] }] }),
  });
  assert.equal(longWritten.status, 201);
  for (const tag of ["production", "staging", "canary", longTag, "remove-paper", "remove-night"]) {
    const tagged = await fetch(`${endpoint}/api/v1/datasets/${long.id}/tags/${tag}`, {
      method: "PUT",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify({ version: 1 }),
    });
    assert.equal(tagged.status, 200, tag);
  }

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
    const url = `${endpoint}/w/${first.id}/datasets/${long.id}`;
    await page.goto(url);
    await examples(page).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: a long name and split stay in the page`);

    await page.getByRole("button", { name: "Versions", exact: true }).click();
    const panel = page.getByRole("region", { name: "Versions" });
    await panel.getByRole("table", { name: "Versions" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: tags stay in the page`);
    const tallest = await panel.evaluate((element) =>
      Math.max(
        ...[...element.querySelectorAll('[role="cell"]')].map(
          (cell) => cell.getBoundingClientRect().height,
        ),
      ),
    );
    assert.ok(tallest <= 44, `${theme}: a row of tags keeps to its 44 px, measured ${tallest}`);
    await shot(page, `datasets-tags-${theme}-360`);

    // Removing a tag, by keyboard, leaves the reading where it was.
    const remove = panel.getByRole("button", { name: `Remove tag remove-${theme}` });
    await remove.focus();
    await page.keyboard.press("Enter");
    await until(async () => (await remove.count()) === 0, "the tag goes away");
    assert.equal(new URL(page.url()).search, "", `${theme}: removing a tag keeps the reading`);

    await page.getByRole("button", { name: "Details", exact: true }).click();
    await page.getByRole("button", { name: "Delete dataset" }).click();
    await page.getByRole("dialog", { name: "Delete dataset" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: a long name stays in the dialog`);
    await page.keyboard.press("Escape");
    await until(() => page.evaluate(() => !document.querySelector("dialog[open]")), "the dialog closes");

    await page.goto(`${url}?tag=${longTag}`);
    await readingSays(page, longTag);
    assert.ok(await noSidewaysScroll(page), `${theme}: a long tag stays in the page`);

    // A control that goes away once pressed hands focus to one that stays.
    await page.goto(`${url}?version=1`);
    await readingSays(page, "version 1");
    await page.getByRole("link", { name: /Read the latest/ }).focus();
    await page.keyboard.press("Enter");
    await until(() => new URL(page.url()).search === "", "the pin goes away");
    assert.equal(
      await page.evaluate(() => document.activeElement?.textContent),
      "Versions",
      `${theme}: focus stays on the page`,
    );
    await closePage(page);
  }

  const page = await openPage(endpoint, { viewport: { width: 1360, height: 860 }, colorScheme: "dark" });
  await page.goto(`${endpoint}/w/${first.id}/datasets`);
  await page.getByRole("table", { name: "Datasets" }).waitFor();
  await shot(page, "datasets-night-1360");
  assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), "night");
  await closePage(page);
});

/** What a colour token computes to in this theme, to compare with a computed style. */
async function tokenColor(page, token) {
  return page.evaluate((name) => {
    const probe = document.createElement("span");
    probe.style.color = `var(${name})`;
    document.body.append(probe);
    const color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }, token);
}

async function createCodeEvaluator(first, name) {
  const created = await fetch(`${endpoint}/api/v1/evaluators`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({
      name,
      kind: "code",
      config: { source: "def evaluate(run, example):\n    return {'score': 1}\n" },
      feedback_keys: ["words"],
    }),
  });
  assert.equal(created.status, 201);
  return created.json();
}

test(
  "an evaluator is made through the form, saved as a revision, tested by a worker and deleted",
  { skip },
  async () => {
    const page = await openPage(endpoint);
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const name = `words-${suffix}`;
    await page.goto(`${endpoint}/w/${first.id}/evaluators/new`);

    // The form is the judge's by default; code says what it is not.
    const form = page.getByRole("form", { name: "Create evaluator" });
    await form.getByLabel("Output schema").waitFor();
    await form.getByLabel("Kind").selectOption("code");
    await page.getByText("This is not a security boundary").waitFor();
    await form.getByLabel("Name", { exact: true }).fill(name);
    await form.getByLabel("Feedback keys").fill("words");

    // A definition the server refuses is marked where it was typed.
    await form.getByLabel("Source").fill("print('no evaluate')\n");
    await form.getByRole("button", { name: "Create evaluator" }).click();
    await page.getByRole("alert").filter({ hasText: "evaluate" }).first().waitFor();
    assert.equal(await form.getByLabel("Source").getAttribute("aria-invalid"), "true");

    await form
      .getByLabel("Source")
      .fill("def evaluate(run, example):\n    return {'key': 'words', 'score': 3}\n");
    await form.getByRole("button", { name: /Create evaluator|Try again/ }).click();
    await page.getByRole("heading", { name, exact: true }).waitFor();

    // A taken name is refused where it was typed.
    await page.goto(`${endpoint}/w/${first.id}/evaluators/new`);
    const again = page.getByRole("form", { name: "Create evaluator" });
    await again.getByLabel("Output schema").waitFor();
    await again.getByLabel("Kind").selectOption("code");
    await again.getByLabel("Name", { exact: true }).fill(name);
    await again.getByLabel("Feedback keys").fill("words");
    await again.getByLabel("Source").fill("def evaluate(run, example):\n    return {}\n");
    await again.getByRole("button", { name: "Create evaluator" }).click();
    await again.getByText("an evaluator of the workspace has this name").waitFor();
    assert.equal(await again.getByLabel("Name", { exact: true }).getAttribute("aria-invalid"), "true");

    // The list reaches it, and it opens at revision 1.
    await page.goto(`${endpoint}/w/${first.id}/evaluators`);
    await page.getByRole("table", { name: "Evaluators" }).waitFor();
    await page.getByRole("link", { name, exact: true }).click();
    await page.getByRole("heading", { name, exact: true }).waitFor();
    await page.getByText("Reading revision").waitFor();

    // Saving writes the next revision; the earlier one stays, read-only.
    await page.getByRole("button", { name: "Edit" }).click();
    const edit = page.getByRole("form", { name: "Save" });
    await edit
      .getByLabel("Source")
      .fill("def evaluate(run, example):\n    return {'key': 'words', 'score': 4}\n");
    await edit.getByRole("button", { name: "Save" }).click();
    await page.getByText("Saved as revision 2.").waitFor();
    await page.getByRole("region", { name: "Source" }).getByText("'score': 4").waitFor();
    assert.equal(await page.getByLabel("Revision", { exact: true }).inputValue(), "2");

    await page.getByRole("link", { name: "Older" }).click();
    await page.getByRole("region", { name: "Source" }).getByText("'score': 3").waitFor();
    assert.equal(await page.getByRole("button", { name: "Edit" }).count(), 0);
    await page.getByRole("link", { name: "Current" }).click();
    await page.getByRole("region", { name: "Source" }).getByText("'score': 4").waitFor();

    // The test runs through the worker, on a run picked here, and stores nothing.
    await page.getByRole("button", { name: "Test", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Test evaluator" });
    await dialog.getByLabel("Project").selectOption({ label: mainProject });
    await dialog.getByRole("radio").first().check();
    await dialog.getByRole("button", { name: "Run test", exact: true }).click();
    await dialog.getByText("Nothing was stored as feedback.").waitFor({ timeout: 60_000 });
    assert.ok((await dialog.locator("ul").textContent()).includes("words"));
    assert.ok((await dialog.locator("ul").textContent()).includes("4"));
    await dialog.getByRole("button", { name: "Close" }).click();
    await until(
      () => page.evaluate(() => !document.querySelector("dialog[open]")),
      "the dialog closes",
    );

    // Delete says what else goes.
    await page.getByRole("button", { name: "Delete" }).click();
    const remove = page.getByRole("dialog", { name: "Delete evaluator" });
    await remove.getByText("Its rules are deleted too").waitFor();
    await remove.getByRole("button", { name: "Delete evaluator" }).click();
    await page.getByRole("heading", { name: "Evaluators", exact: true }).waitFor();
    await until(
      async () => (await page.getByRole("link", { name, exact: true }).count()) === 0,
      "the evaluator is gone",
    );
    await closePage(page);
  },
);

test(
  "the evaluator screens hold at phone width, by keyboard, in both themes, and a judge's test says it is charged",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const stored = await createCodeEvaluator(first, `phone_${suffix}_${"long_name_".repeat(10)}`);
    const secondRevision = await fetch(`${endpoint}/api/v1/evaluators/${stored.id}`, {
      method: "PUT",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify({
        name: stored.name,
        kind: "code",
        config: stored.config,
        feedback_keys: stored.feedback_keys,
      }),
    });
    assert.equal(secondRevision.status, 200);

    for (const [theme, colorScheme] of [
      ["paper", "light"],
      ["night", "dark"],
    ]) {
      const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
      await page.goto(`${endpoint}/w/${first.id}/evaluators`);
      await page.getByRole("table", { name: "Evaluators" }).waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the list`);
      await shot(page, `evaluators-${theme}-360`);

      await page.goto(`${endpoint}/w/${first.id}/evaluators/${stored.id}`);
      await page.getByRole("region", { name: "Source" }).waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the evaluator`);
      await shot(page, `evaluator-${theme}-360`);

      // Worked by keyboard, the focus ring shows.
      await page.getByRole("button", { name: "Edit" }).focus();
      const ring = await page.evaluate(
        () => getComputedStyle(document.activeElement).outlineStyle,
      );
      assert.equal(ring, "solid", `${theme}: the focus ring shows`);
      await page.keyboard.press("Enter");
      await page.getByRole("form", { name: "Save" }).waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the edit form`);
      await shot(page, `evaluator-edit-${theme}-360`);
      await page.goto(`${endpoint}/w/${first.id}/evaluators/${stored.id}`);

      // The test dialog fits the phone.
      await page.getByRole("button", { name: "Test", exact: true }).focus();
      await page.keyboard.press("Enter");
      const dialog = page.getByRole("dialog", { name: "Test evaluator" });
      await dialog.getByLabel("Project").waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the test dialog`);
      await shot(page, `evaluator-test-${theme}-360`);
      // A picked run is ink: no browser colour, and no accent, which is for attention.
      await dialog.getByLabel("Project").selectOption({ label: mainProject });
      const radio = dialog.getByRole("radio").first();
      await radio.waitFor();
      assert.equal(
        await radio.evaluate((element) => getComputedStyle(element).accentColor),
        await tokenColor(page, "--ink"),
        `${theme}: the radio is ink`,
      );
      await page.keyboard.press("Escape");
      await until(
        () => page.evaluate(() => !document.querySelector("dialog[open]")),
        "the dialog closes",
      );

      // A refused number leaves Read beside its field.
      await page.getByLabel("Revision", { exact: true }).fill("99");
      await page.getByRole("button", { name: "Read" }).click();
      await page.getByText("Enter a number from 1 to 2.").waitFor();
      const [fieldTop, readTop] = await Promise.all([
        page.getByLabel("Revision", { exact: true }).evaluate((e) => e.getBoundingClientRect().top),
        page.getByRole("button", { name: "Read" }).evaluate((e) => e.getBoundingClientRect().top),
      ]);
      assert.ok(Math.abs(fieldTop - readTop) <= 1, `${theme}: Read stays beside its field`);
      await shot(page, `evaluator-revision-refused-${theme}-360`);

      // The link that goes away at the end hands focus to the one that stays.
      await page.getByRole("link", { name: "Older" }).focus();
      await page.keyboard.press("Enter");
      await page.getByText(", read-only").waitFor();
      await until(
        () => page.evaluate(() => document.activeElement?.textContent === "Newer"),
        `${theme}: focus moves to Newer`,
      );

      // A refusal far above the button comes into view, and focus stays on the button.
      await page.goto(`${endpoint}/w/${first.id}/evaluators/new`);
      const taken = page.getByRole("form", { name: "Create evaluator" });
      await taken.getByLabel("Output schema").waitFor();
      await taken.getByLabel("Kind").selectOption("code");
      await taken.getByLabel("Name", { exact: true }).fill(stored.name);
      await taken.getByLabel("Source").fill("def evaluate(run, example):\n    return {}\n");
      await taken.getByLabel("Feedback keys").fill("words");
      await taken.getByRole("button", { name: "Create evaluator" }).focus();
      await page.keyboard.press("Enter");
      const refusal = taken.getByRole("alert").first();
      await refusal.waitFor();
      await until(
        () =>
          refusal.evaluate((element) => {
            const box = element.getBoundingClientRect();
            return box.top >= 0 && box.bottom <= window.innerHeight;
          }),
        `${theme}: the refusal comes into view`,
      );
      assert.equal(
        await page.evaluate(() => document.activeElement?.textContent),
        "Create evaluator",
        `${theme}: focus stays on the button`,
      );
      await shot(page, `evaluator-refused-${theme}-360`);

      // The judge form, and that a judge's test says it is charged. No model is called:
      // the test is not run, and this page has no credential to run it with.
      await page.goto(`${endpoint}/w/${first.id}/evaluators/new`);
      const form = page.getByRole("form", { name: "Create evaluator" });
      await form.getByLabel("Output schema").waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the judge form`);
      await shot(page, `evaluator-new-${theme}-360`);
      await form.getByRole("button", { name: "Add message" }).click();
      await form.getByRole("button", { name: "Remove message 2" }).focus();
      await page.keyboard.press("Enter");
      await until(
        () => page.evaluate(() => document.activeElement?.textContent === "Add message"),
        `${theme}: focus moves to Add message`,
      );
      await form.getByRole("button", { name: "Test this definition" }).click();
      const judgeDialog = page.getByRole("dialog", { name: "Test evaluator" });
      await judgeDialog.getByRole("button", { name: "Run test (spends money)" }).waitFor();
      assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the judge test`);
      await closePage(page);
    }
  },
);

/** A select by its label alone: a select's label text also holds its options. */
const picker = (form, label) =>
  form.locator("label", { hasText: new RegExp(`^${label}`) }).locator("select");

test(
  "a rule is made through the form, refused where it is wrong, backfilled, edited and deleted",
  { skip },
  async () => {
    const page = await openPage(endpoint);
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const evaluator = await createCodeEvaluator(first, `rule_words_${suffix}`);
    const name = `rule-${suffix}`;

    // An evaluator's Create a rule opens the form with that evaluator chosen.
    await page.goto(`${endpoint}/w/${first.id}/rules?create=true&evaluator=${evaluator.id}`);
    const form = page.getByRole("form", { name: "Create rule" });
    await picker(form, "Evaluator").waitFor();
    assert.equal(await picker(form, "Evaluator").inputValue(), evaluator.id);
    await form.getByText("root runs only").waitFor();
    await form.getByLabel("Name", { exact: true }).fill(name);
    await picker(form, "Project").selectOption({ label: mainProject });

    // A number typed only in part reads as empty to the page, and is refused rather than dropped.
    const tokensAtLeast = form.getByLabel("Tokens at least");
    await tokensAtLeast.pressSequentially("1e");
    await form.getByRole("button", { name: "Create rule" }).click();
    await form.getByText("Tokens at least: enter a number of 0 or more.").waitFor();
    await tokensAtLeast.fill("");

    // What the server refuses is marked where it was typed.
    await form.getByLabel("Grace period (seconds)").fill("4000");
    await form.getByRole("button", { name: "Create rule" }).click();
    await form.getByText("must be 0 to 3600").waitFor();
    assert.equal(
      await form.getByLabel("Grace period (seconds)").getAttribute("aria-invalid"),
      "true",
    );
    await form.getByLabel("Grace period (seconds)").fill("0");
    await form.getByRole("button", { name: "Create rule" }).click();
    await page.getByRole("heading", { name, exact: true }).waitFor();

    // The rule's page shows it keeps up, and offers its jobs.
    const keepingUp = page.getByRole("region", { name: "Keeping up" });
    await keepingUp.getByText("Watermark lag").waitFor();
    const jobs = keepingUp.getByRole("link", { name: "See this rule's jobs" });
    assert.match(await jobs.getAttribute("href"), /\/settings\/jobs\?rule_id=/);
    await page.getByText("this rule evaluates root runs only").waitFor();

    // A range ending in the future is refused on To; an open one starts.
    const iso = (ms) => new Date(ms).toISOString().slice(0, 16);
    const dayMs = 86_400_000;
    await page.getByRole("button", { name: "Backfill" }).click();
    const dialog = page.getByRole("dialog", { name: "Backfill" });
    await dialog.getByText("At most 400 days").waitFor();
    await dialog.getByLabel("From").fill(iso(Date.now() - dayMs));
    // A date typed only in part is not "end at now".
    await dialog.getByLabel("To").pressSequentially("12");
    await dialog.getByRole("button", { name: "Start backfill" }).click();
    await dialog.getByText("Finish this date").waitFor();
    assert.equal(await dialog.getByLabel("To").getAttribute("aria-invalid"), "true");
    await dialog.getByLabel("To").fill(iso(Date.now() + dayMs));
    await dialog.getByRole("button", { name: "Start backfill" }).click();
    await dialog.getByText("must not be in the future").waitFor();
    assert.equal(await dialog.getByLabel("To").getAttribute("aria-invalid"), "true");
    await dialog.getByLabel("To").fill("");
    await dialog.getByRole("button", { name: /Start backfill|Try again/ }).click();
    await page.getByText("Backfill started.").waitFor();
    await until(
      () => page.evaluate(() => !document.querySelector("dialog[open]")),
      "the dialog closes",
    );

    // Its progress reaches the page as it polls, until the range is walked.
    const progress = page.getByRole("region", { name: "Backfill" });
    await progress.getByText("Runs scanned").waitFor();
    await until(
      async () => (await progress.getByText("done", { exact: true }).count()) === 1,
      "the backfill finishes",
      90_000,
    );
    assert.ok(
      Number((await progress.getByText("Runs scanned").locator("..").textContent()).match(/\d+/)?.[0]) > 0,
      "it scanned the project's runs",
    );

    // Editing writes the fields back; a filter set here is read back into them.
    await page.getByRole("button", { name: "Edit" }).click();
    const edit = page.getByRole("form", { name: "Save" });
    await edit.getByLabel("Tag").fill("rule-tag");
    await edit.getByLabel("Sampling rate").fill("0.5");
    await edit.getByRole("button", { name: "Save" }).click();
    await page.getByText("Saved.").waitFor();
    await page.getByRole("region", { name: "Filter" }).getByText("rule-tag").waitFor();
    await page.getByRole("button", { name: "Edit" }).click();
    await page.getByRole("form", { name: "Save" }).getByLabel("Tag").waitFor();
    assert.equal(
      await page.getByRole("form", { name: "Save" }).getByLabel("Tag").inputValue(),
      "rule-tag",
    );
    await page.getByRole("button", { name: "Cancel" }).click();

    // The list reaches it; delete says what goes.
    await page.getByRole("link", { name: "All rules" }).click();
    await page.getByRole("table", { name: "Rules" }).waitFor();
    await page.getByRole("link", { name, exact: true }).click();
    await page.getByRole("button", { name: "Delete" }).click();
    const remove = page.getByRole("dialog", { name: "Delete rule" });
    await remove.getByText("queued jobs are cancelled").waitFor();
    await remove.getByRole("button", { name: "Delete rule" }).click();
    await page.getByRole("heading", { name: "Rules", exact: true }).waitFor();
    await until(
      async () => (await page.getByRole("link", { name, exact: true }).count()) === 0,
      "the rule is gone",
    );
    await closePage(page);
  },
);

test("the rule screens hold at phone width, by keyboard, in both themes", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const evaluator = await createCodeEvaluator(first, `rule_phone_${suffix}`);
  const created = await fetch(`${endpoint}/api/v1/evaluator-rules`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": first.id },
    body: JSON.stringify({
      name: `phone_rule_${suffix}_${"long_name_".repeat(10)}`,
      evaluator_id: evaluator.id,
      target_kind: "project",
      project_id: mainProjectId,
      filter: { op: "or", filters: [{ op: "has_tag", tag: "a" }, { op: "has_tag", tag: "b" }] },
    }),
  });
  assert.equal(created.status, 201);
  const rule = await created.json();

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
    await page.goto(`${endpoint}/w/${first.id}/rules`);
    await page.getByRole("table", { name: "Rules" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the list`);
    await shot(page, `rules-${theme}-360`);

    await page.goto(`${endpoint}/w/${first.id}/rules/${rule.id}`);
    await page.getByRole("region", { name: "Keeping up" }).getByText("Watermark lag").waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the rule`);
    await shot(page, `rule-${theme}-360`);
    await page.locator("dd a").first().waitFor();
    assert.ok(
      await page.evaluate(() =>
        [...document.querySelectorAll("dd a")].every((a) => a.getBoundingClientRect().height >= 44),
      ),
      `${theme}: the target and evaluator links are 44 px tall`,
    );

    // Worked by keyboard, with the focus ring showing.
    await page.getByRole("button", { name: "Edit" }).focus();
    assert.equal(
      await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
      "solid",
      `${theme}: the focus ring shows`,
    );
    await page.keyboard.press("Enter");
    const form = page.getByRole("form", { name: "Save" });
    await form.getByLabel("Name", { exact: true }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.tagName === "INPUT"),
      `${theme}: focus moves into the form`,
    );
    await form.getByText("cannot show it").waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the form`);
    await shot(page, `rule-edit-${theme}-360`);

    // The filter the fields cannot show stays until it is replaced, and focus follows.
    await form.getByRole("button", { name: "Replace it with fields" }).focus();
    await page.keyboard.press("Enter");
    await form.getByLabel("Run type").waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.getAttribute("name") === "run_type"),
      `${theme}: focus moves to the first filter field`,
    );
    await form.getByRole("button", { name: "Cancel" }).click();
    await page.getByRole("button", { name: "Edit" }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.textContent === "Edit"),
      `${theme}: focus returns to Edit`,
    );

    // The backfill dialog fits the phone, and a refused range is marked on its field.
    await page.getByRole("button", { name: "Backfill" }).focus();
    await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog", { name: "Backfill" });
    await dialog.getByLabel("From").waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the dialog`);
    await shot(page, `rule-backfill-${theme}-360`);
    await dialog.getByRole("button", { name: "Start backfill" }).click();
    await dialog.getByText("Choose where the range starts.").waitFor();
    assert.equal(await dialog.getByLabel("From").getAttribute("aria-invalid"), "true");
    await page.keyboard.press("Escape");
    await until(
      () => page.evaluate(() => !document.querySelector("dialog[open]")),
      "the dialog closes",
    );

    // The new-rule form holds at phone width.
    await page.goto(`${endpoint}/w/${first.id}/rules?create=true`);
    await picker(page.getByRole("form", { name: "Create rule" }), "Evaluator").waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the new form`);
    await shot(page, `rule-new-${theme}-360`);

    // All rules closes the form; focus goes on to the control that stays.
    await page.getByRole("link", { name: "All rules" }).focus();
    await page.keyboard.press("Enter");
    await page.getByRole("link", { name: "New rule" }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.textContent === "New rule"),
      `${theme}: focus goes to New rule`,
    );
    await closePage(page);
  }
});

/** An OpenAI-compatible provider on loopback, so an experiment spends nothing. */
async function startFakeProvider() {
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => {
      body += chunk;
    });
    request.on("end", () => {
      provider.calls += 1;
      const { model } = JSON.parse(body);
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: `chatcmpl-${provider.calls}`,
          object: "chat.completion",
          created: 1,
          model,
          choices: [
            { index: 0, message: { role: "assistant", content: "the answer" }, finish_reason: "stop" },
          ],
          usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
        }),
      );
    });
  });
  const provider = { calls: 0, server, baseUrl: "" };
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  provider.baseUrl = `http://127.0.0.1:${server.address().port}/v1`;
  return provider;
}

/** A dataset, a credential for the fake provider and a code evaluator to run with. */
async function experimentSeed(first, label, provider) {
  const post = async (path, body) => {
    const response = await fetch(`${endpoint}/api/v1${path}`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify(body),
    });
    assert.equal(response.status, 201, `${path}: ${await response.clone().text()}`);
    return response.json();
  };
  const dataset = await post("/datasets", { name: `exp-${label}-${suffix}` });
  await post(`/datasets/${dataset.id}/examples`, {
    examples: [
      { inputs: { question: "first" }, outputs: { answer: "1" }, splits: ["base"] },
      { inputs: { question: "second" }, outputs: { answer: "2" }, splits: ["base"] },
    ],
  });
  const credential = await post("/provider-credentials", {
    name: `local-${label}-${suffix}`,
    base_url: provider.baseUrl,
    api_key: "not-a-real-key",
    default_model: "local-model",
  });
  const evaluator = await createCodeEvaluator(first, `exp_${label}_${suffix}`);
  return { dataset, credential, evaluator };
}

test(
  "an experiment is started through the form, refused where it is wrong, watched and deleted",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const provider = await startFakeProvider();
    try {
      const { dataset, credential, evaluator } = await experimentSeed(first, "form", provider);
      const page = await openPage(endpoint);
      const name = `experiment-${suffix}`;
      await page.goto(`${endpoint}/w/${first.id}/experiments/new?dataset=${dataset.id}`);
      const form = page.getByRole("form", { name: "Start experiment" });
      const start = form.getByRole("button", { name: /^Start experiment \(spends money/ });
      await picker(form, "Credential").waitFor();
      await picker(form, "Credential").selectOption(credential.id);
      assert.equal(await form.getByLabel("Model").inputValue(), "local-model");
      await form.getByRole("checkbox", { name: evaluator.name }).check();

      // A variable the target cannot have is refused on the message that holds it.
      const content = form.getByLabel("Content of message 1");
      await content.fill("{{ outputs.answer }}");
      await start.click();
      await until(
        async () => (await content.getAttribute("aria-invalid")) === "true",
        "the refused message is marked",
      );
      assert.equal(provider.calls, 0, "nothing ran");

      await content.fill("Answer {{ inputs.question }}");
      await form.getByLabel("Name", { exact: true }).fill(name);
      await start.click();
      await page.getByRole("heading", { name, exact: true }).waitFor();

      // Polling carries it to the end with nobody touching the page.
      const progress = page.getByRole("region", { name: "Progress" });
      await until(
        async () => /finished/.test((await progress.locator("output").first().textContent()) ?? ""),
        "the experiment finishes",
        90_000,
      );
      assert.equal(provider.calls, 2, "one call per example");
      assert.equal(await page.getByRole("button", { name: "Cancel run" }).count(), 0);

      // A run that ended before a poll saw a row still shows what it wrote, with no press.
      const results = page.getByRole("region", { name: "Results" });
      const table = results.getByRole("table", { name: "Results" });
      await table.getByText("the answer").first().waitFor();
      assert.equal(await results.getByText("It has no runs of an example.").count(), 0);
      // The rows do not move by themselves once there are some, and Refresh brings the rest.
      await results.getByRole("button", { name: "Refresh" }).click();
      await until(
        async () => (await table.getByRole("row").count()) === 3,
        "a header and one row per example",
      );
      await page.getByRole("region", { name: "Feedback" }).getByText("words").waitFor();
      await shot(page, "experiment-finished");

      // The table starts at the page's gutter, numeric heads end over their numbers, and the
      // 44 px link of the Dataset fact stays level with the values beside it.
      const layout = await page.evaluate(() => {
        const box = (element) => element.getBoundingClientRect();
        const heads = [...document.querySelectorAll('main [role="columnheader"]')];
        const head = (name) => heads.find((element) => element.textContent === name);
        const fact = (name) =>
          [...document.querySelectorAll("main dt")].find((dt) => dt.textContent === name)
            .nextElementSibling;
        const results = [...document.querySelectorAll("main h2")].find(
          (heading) => heading.textContent === "Results",
        );
        const middle = (rect) => rect.top + rect.height / 2;
        return {
          gutter: Math.abs(box(head("Input")).left - box(results).left),
          headEnd: Math.abs(box(head("Tokens")).right - box(head("Tokens").querySelector("span span")).right),
          level: Math.abs(
            middle(box(fact("Dataset").querySelector("a"))) -
              middle(box(fact("Version").firstElementChild)),
          ),
        };
      });
      assert.ok(layout.gutter <= 1, `the results start at the gutter: ${layout.gutter}`);
      assert.ok(layout.headEnd <= 1, `a numeric head ends over its numbers: ${layout.headEnd}`);
      assert.ok(layout.level <= 3, `the Dataset fact is level: ${layout.level}`);

      // Retry says what it costs; dismissing it leaves focus on the button.
      await page.getByRole("button", { name: "Retry failed" }).click();
      const retry = page.getByRole("dialog", { name: "Retry failed" });
      await retry.getByText("spends money through the credential").waitFor();
      await page.keyboard.press("Escape");
      await until(
        () => page.evaluate(() => document.activeElement?.textContent === "Retry failed"),
        "focus returns to Retry failed",
      );

      // On the list it reads with its scores.
      await page.getByRole("link", { name: "All experiments" }).click();
      const list = page.getByRole("table", { name: "Experiments" });
      const row = list.getByRole("row", { name: new RegExp(name) });
      await row.getByText(dataset.name).waitFor();
      await row.getByText("orrery").waitFor();
      await shot(page, "experiments-list");

      await row.getByRole("link", { name }).click();
      await page.getByRole("heading", { name, exact: true }).waitFor();
      await page.getByRole("button", { name: "Delete" }).click();
      const remove = page.getByRole("dialog", { name: "Delete experiment" });
      await remove.getByRole("button", { name: "Delete experiment" }).click();
      await page.getByRole("heading", { name: "Experiments", exact: true }).waitFor();
      await until(
        async () => (await page.getByRole("link", { name, exact: true }).count()) === 0,
        "the experiment is gone from the list",
      );
      await closePage(page);
    } finally {
      provider.server.close();
    }
  },
);

test("experiments on one dataset compare side by side, and hold at phone width", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const provider = await startFakeProvider();
  try {
    const { dataset, credential, evaluator } = await experimentSeed(first, "compare", provider);
    const start = async (name) => {
      const started = await fetch(`${endpoint}/api/v1/experiments`, {
        method: "POST",
        headers: { "content-type": "application/json", "x-workspace-id": first.id },
        body: JSON.stringify({
          name,
          dataset_id: dataset.id,
          evaluator_ids: [evaluator.id],
          target: {
            kind: "chat_completion",
            provider_credential_id: credential.id,
            model: "local-model",
            messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
          },
        }),
      });
      assert.equal(started.status, 202);
      return started.json();
    };
    const baseline = await start(`compare-base-${suffix}`);
    const second = await start(`compare-next-${suffix}`);
    for (const experiment of [baseline, second]) {
      await until(
        async () => {
          const response = await fetch(`${endpoint}/api/v1/experiments/${experiment.id}`, {
            headers: { "x-workspace-id": first.id },
          });
          const body = await response.json();
          return body.progress?.state === "finished" && body.aggregates.run_count === 2;
        },
        "the experiment finishes",
        90_000,
      );
    }
    assert.ok(provider.calls >= 4, "both experiments ran each example");

    const page = await openPage(endpoint);
    const ids = `${baseline.id},${second.id}`;
    const url = `${endpoint}/w/${first.id}/experiments/compare?ids=${ids}`;
    await page.goto(url);
    const table = page.getByRole("table", { name: "Comparison" });
    await table.waitFor();
    await until(async () => (await table.getByRole("row").count()) === 3, "a head and two examples");
    const band = page.getByRole("region", { name: `compare-base-${suffix}` });
    await band.getByText("baseline", { exact: true }).waitFor();
    // Each result links to its trace.
    assert.match((await table.getByRole("link").first().getAttribute("href")) ?? "", /\/traces\//);
    await shot(page, "comparison");

    // The band links back; Remove drops an experiment from the URL and hands focus on.
    await page
      .getByRole("button", { name: `Remove compare-next-${suffix} from the comparison` })
      .click();
    await until(
      async () => !page.url().includes(second.id),
      "the removed experiment leaves the URL",
    );
    assert.equal(await page.evaluate(() => document.activeElement?.textContent), "Refresh");
    await until(
      async () => (await page.getByRole("region", { name: `compare-next-${suffix}` }).count()) === 0,
      "the band drops it",
    );

    // A picker adds it again, from experiments of the same dataset.
    const picker2 = page.getByLabel("Add an experiment");
    await picker2.selectOption(second.id);
    // Choosing adds nothing until Add, since arrow keys on a closed select change its value.
    assert.ok(!page.url().includes(second.id), "the choice alone does not add it");
    await page.getByRole("button", { name: "Add", exact: true }).click();
    await page.getByRole("region", { name: `compare-next-${suffix}` }).waitFor();

    // Compare on an experiment's page opens the comparison on that experiment.
    await page.goto(`${endpoint}/w/${first.id}/experiments/${baseline.id}`);
    await page.getByRole("link", { name: "Compare", exact: true }).click();
    await until(
      async () => page.url().includes(`ids=${baseline.id}`),
      "Compare opens the comparison on this experiment",
    );

    // Arrow keys change a closed select's value in Chromium on Linux: nothing is added yet.
    const closedPicker = page.getByLabel("Add an experiment");
    await closedPicker.focus();
    await page.keyboard.press("ArrowDown");
    assert.ok(!page.url().includes(second.id), "an arrow key on the picker adds nothing");

    // A name with no break must not print over the heads beside it, and the word worse and
    // a failed run's word stay readable beside what the column cuts.
    await page.route("**/api/v1/experiments/compare", async (route) => {
      const response = await route.fetch();
      const body = await response.json();
      const named = body.experiments.find((item) => item.id === second.id);
      if (named) {
        named.name = "support_agent_gpt_4o_mini_temperature_0_7_nightly";
      }
      const worse = body.rows[0]?.results[second.id]?.[0];
      const [firstKey] = Object.keys(worse?.feedback ?? {});
      if (worse && firstKey) {
        worse.feedback[firstKey][0].score = -123456.789;
      }
      const failed = body.rows[1]?.results[second.id]?.[0];
      if (failed) {
        Object.assign(failed, {
          status: "error",
          error_preview: "the tool returned nothing",
          outputs_preview: null,
        });
      }
      await route.fulfill({ response, json: body });
    });
    await page.goto(url);
    const longTable = page.getByRole("table", { name: "Comparison" });
    await longTable.waitFor();
    await longTable.getByText("worse").first().waitFor();
    const fits = (selector) =>
      longTable.evaluate(
        (table, css) =>
          [...table.querySelectorAll(css)].every(
            (element) => element.scrollWidth <= element.clientWidth + 1,
          ),
        selector,
      );
    assert.ok(await fits("[role=columnheader] button"), "a long head stays in its column");
    assert.ok(
      await longTable.evaluate((table) =>
        [...table.querySelectorAll("[role=cell]")]
          .filter((cell) => cell.textContent.includes("worse"))
          .every((cell) => cell.scrollWidth <= cell.clientWidth + 1),
      ),
      "the word worse is not cut",
    );
    await longTable.getByRole("link", { name: /^error the tool returned nothing/ }).waitFor();
    await shot(page, "comparison-long");
    await page.unrouteAll({ behavior: "ignoreErrors" });

    await closePage(page);

    for (const [theme, colorScheme] of [
      ["paper", "light"],
      ["night", "dark"],
    ]) {
      const phone = await openPage(endpoint, {
        viewport: { width: 360, height: 780 },
        colorScheme,
      });
      // One score below the baseline, so the accent shows beside its word.
      await phone.route("**/api/v1/experiments/compare", async (route) => {
        const response = await route.fetch();
        const body = await response.json();
        const results = body.rows[0]?.results[second.id];
        const [firstKey] = Object.keys(results?.[0]?.feedback ?? {});
        if (firstKey) {
          results[0].feedback[firstKey][0].score = -1;
        }
        await route.fulfill({ response, json: body });
      });
      await phone.goto(url);
      const phoneTable = phone.getByRole("table", { name: "Comparison" });
      await phoneTable.waitFor();
      await phone.getByRole("region", { name: `compare-next-${suffix}` }).waitFor();
      await phoneTable.getByText("worse").first().waitFor();
      assert.ok(await noSidewaysScroll(phone), `${theme}: no sideways scroll on the comparison`);
      await shot(phone, `comparison-${theme}-360`);

      // Worked by keyboard, with the focus ring showing.
      await phone.getByRole("button", { name: "Refresh" }).focus();
      assert.equal(
        await phone.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
        "solid",
        `${theme}: the focus ring shows`,
      );
      await phone.keyboard.press("Tab");
      assert.equal(
        await phone.evaluate(() => document.activeElement?.tagName),
        "BUTTON",
        `${theme}: the next control takes focus`,
      );

      // With nothing picked the page says so.
      await phone.goto(`${endpoint}/w/${first.id}/experiments/compare`);
      await phone.getByText("Pick one to 10 experiments").waitFor();
      assert.ok(await noSidewaysScroll(phone), `${theme}: no sideways scroll when empty`);
      await shot(phone, `comparison-empty-${theme}-360`);

      // A hand-edited link with an unbroken id is told in place and does not widen the page.
      await phone.unrouteAll({ behavior: "ignoreErrors" });
      await phone.route("**/api/v1/experiments/compare", (route) =>
        route.fulfill({
          status: 400,
          json: { error: { code: "invalid", message: "must name experiments on one dataset" } },
        }),
      );
      await phone.goto(
        `${endpoint}/w/${first.id}/experiments/compare?ids=${baseline.id},${"x".repeat(200)}`,
      );
      await phone.getByText("must name experiments on one dataset").waitFor();
      assert.ok(await noSidewaysScroll(phone), `${theme}: no sideways scroll for a long id`);
      await closePage(phone);
    }
  } finally {
    provider.server.close();
  }
});

test(
  "the experiment screens hold at phone width, by keyboard, in both themes",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const provider = await startFakeProvider();
    try {
      const { dataset, credential, evaluator } = await experimentSeed(first, "phone", provider);
      const started = await fetch(`${endpoint}/api/v1/experiments`, {
        method: "POST",
        headers: { "content-type": "application/json", "x-workspace-id": first.id },
        body: JSON.stringify({
          name: `phone_experiment_${suffix}_${"long_name_".repeat(10)}`,
          dataset_id: dataset.id,
          evaluator_ids: [evaluator.id],
          target: {
            kind: "chat_completion",
            provider_credential_id: credential.id,
            model: "local-model",
            messages: [{ role: "user", content: "Answer {{ inputs.question }}" }],
          },
        }),
      });
      assert.equal(started.status, 202);
      const experiment = await started.json();

      for (const [theme, colorScheme] of [
        ["paper", "light"],
        ["night", "dark"],
      ]) {
        const page = await openPage(endpoint, {
          viewport: { width: 360, height: 780 },
          colorScheme,
        });
        await page.goto(`${endpoint}/w/${first.id}/experiments`);
        await page.getByRole("table", { name: "Experiments" }).waitFor();
        assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the list`);
        await shot(page, `experiments-${theme}-360`);

        // The longest values a real run can carry, one unbroken, must wrap and not widen it.
        const longKey = `retrieval_context_precision_${"x".repeat(40)}`;
        await page.route(`**/api/v1/experiments/${experiment.id}`, async (route) => {
          const response = await route.fetch();
          const body = await response.json();
          body.aggregates.feedback_stats[longKey] = { n: 1, avg: 0.5 };
          body.runner_config.evaluators[0].name = longKey;
          await route.fulfill({ response, json: body });
        });
        await page.goto(`${endpoint}/w/${first.id}/experiments/${experiment.id}`);
        await page.getByRole("region", { name: "Results" }).waitFor();
        await page.getByRole("region", { name: "What it runs" }).waitFor();
        await page.getByRole("region", { name: "Feedback" }).getByText(longKey).waitFor();
        assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the experiment`);
        await shot(page, `experiment-${theme}-360`);

        // Worked by keyboard, with the focus ring showing.
        await page.getByRole("button", { name: "Delete" }).focus();
        assert.equal(
          await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
          "solid",
          `${theme}: the focus ring shows`,
        );
        await page.keyboard.press("Enter");
        const dialog = page.getByRole("dialog", { name: "Delete experiment" });
        await dialog.getByRole("button", { name: "Cancel" }).waitFor();
        assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the dialog`);
        await page.keyboard.press("Escape");
        await until(
          () => page.evaluate(() => document.activeElement?.textContent === "Delete"),
          `${theme}: focus returns to Delete`,
        );

        await page.goto(`${endpoint}/w/${first.id}/experiments/new?dataset=${dataset.id}`);
        const form = page.getByRole("form", { name: "Start experiment" });
        await picker(form, "Credential").waitFor();
        assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the form`);
        await shot(page, `experiment-new-${theme}-360`);
        await form.getByLabel("Name", { exact: true }).focus();
        await page.keyboard.press("Tab");
        assert.equal(
          await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
          "solid",
          `${theme}: the focus ring shows in the form`,
        );
        await closePage(page);
      }
    } finally {
      provider.server.close();
    }
  },
);

async function putFeedbackConfig(workspaceId, key, config) {
  const response = await fetch(`${endpoint}/api/v1/feedback-configs/${encodeURIComponent(key)}`, {
    method: "PUT",
    headers: { "content-type": "application/json", "x-workspace-id": workspaceId },
    body: JSON.stringify({ config }),
  });
  assert.equal(response.status, 200, await response.clone().text());
}

async function rootRunIds(workspaceId, count) {
  const to = new Date(Date.now() + 60_000).toISOString();
  const from = new Date(Date.now() - 2 * 3_600_000).toISOString();
  const page = await api(endpoint, "/runs/query", {
    workspaceId,
    body: { project_ids: [mainProjectId], time_range: { from, to }, root_only: true, limit: count },
  });
  assert.ok(page.items.length >= count, `${count} runs to review`);
  return page.items.slice(0, count).map((run) => run.id);
}

async function queueWithItems(workspaceId, name, rubricItems, runIds) {
  const created = await fetch(`${endpoint}/api/v1/annotation-queues`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-workspace-id": workspaceId },
    body: JSON.stringify({ name, rubric_items: rubricItems }),
  });
  assert.equal(created.status, 201, await created.clone().text());
  const queue = await created.json();
  if (runIds.length > 0) {
    const added = await fetch(`${endpoint}/api/v1/annotation-queues/${queue.id}/items`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": workspaceId },
      body: JSON.stringify({ run_ids: runIds }),
    });
    assert.equal(added.status, 201, await added.clone().text());
  }
  return queue;
}

test(
  "a review queue is made through the form, reviewed in the loop and deleted",
  { skip },
  async () => {
    const first = workspaces.find((item) => item.name !== "ui-e2e-second");
    const key = `quality_${suffix}`;
    await putFeedbackConfig(first.id, key, { type: "continuous", min: 0, max: 1 });

    const page = await openPage(endpoint);
    await page.goto(`${endpoint}/w/${first.id}/queues`);
    await page.getByRole("link", { name: "New review queue" }).click();
    const form = page.getByRole("form", { name: "New review queue" });
    await form.getByRole("button", { name: "Add rubric item" }).click();
    await form.getByLabel("Feedback key 1").selectOption(key);
    await form.getByLabel("Required").check();
    await form.getByRole("button", { name: "Create queue" }).click();
    await form.getByText("Enter a name.").waitFor();
    const queueName = `queue_${suffix}`;
    await form.getByLabel("Name", { exact: true }).fill(queueName);
    await form.getByRole("button", { name: "Create queue" }).click();
    await page.getByRole("heading", { level: 1, name: queueName }).waitFor();
    await page.getByText("No items yet").waitFor();
    const queueId = new URL(page.url()).pathname.split("/").pop();

    const runIds = await rootRunIds(first.id, 3);
    const added = await fetch(`${endpoint}/api/v1/annotation-queues/${queueId}/items`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: JSON.stringify({ run_ids: runIds }),
    });
    assert.equal(added.status, 201);

    await page.reload();
    await page.getByRole("table", { name: "Items" }).getByRole("row").nth(3).waitFor();
    await page.getByRole("link", { name: "Start reviewing" }).click();

    const review = page.getByRole("form", { name: "Review" });
    const score = review.getByLabel("Score (0 to 1)");
    await score.waitFor();
    await page.getByText(/^Reserved until/).waitFor();

    // An empty required item is refused where it is, and nothing is sent.
    await review.getByRole("button", { name: "Submit" }).click();
    await review.getByText("This item needs an answer.").waitFor();

    await score.fill("0.5");
    await review.getByRole("button", { name: "Submit" }).click();
    await page.getByText("Saved.").waitFor();
    await until(
      async () => (await review.getByLabel("Score (0 to 1)").inputValue()) === "",
      "the next item has a clean form",
    );

    await review.getByRole("button", { name: "Skip" }).click();
    await page.getByText("Skipped.").waitFor();

    // The third item is submitted behind this page's back: the 409 moves on, in words.
    await until(
      async () => (await review.getByLabel("Score (0 to 1)").inputValue()) === "",
      "the third item is shown",
    );
    const reserved = await fetch(`${endpoint}/api/v1/annotation-queues/${queueId}/items/next`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-workspace-id": first.id },
      body: "{}",
    });
    assert.equal(reserved.status, 200);
    const third = await reserved.json();
    const behind = await fetch(
      `${endpoint}/api/v1/annotation-queues/${queueId}/items/${third.id}/submit`,
      {
        method: "POST",
        headers: { "content-type": "application/json", "x-workspace-id": first.id },
        body: JSON.stringify({ status: "completed", scores: [{ key, score: 1 }] }),
      },
    );
    assert.equal(behind.status, 200, await behind.clone().text());
    await review.getByLabel("Score (0 to 1)").fill("1");
    await review.getByRole("button", { name: "Submit" }).click();
    await page.getByText(/Another reviewer holds that item/).waitFor();
    await page.getByText("Nothing left to review").waitFor();

    // The counts and the items now say what happened.
    await page.getByRole("link", { name: "Back to the queue" }).first().click();
    await page.getByRole("heading", { level: 1, name: queueName }).waitFor();
    const facts = page.locator("dl").first();
    await facts.getByText("Completed").waitFor();
    await until(
      async () =>
        (await facts.locator("div", { hasText: "Completed" }).locator("dd").innerText()) === "2",
      "two completed",
    );
    assert.equal(
      await facts.locator("div", { hasText: "Skipped" }).locator("dd").innerText(),
      "1",
    );

    await page.getByRole("button", { name: "Delete", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Delete this review queue?" });
    await dialog.getByRole("button", { name: "Delete" }).click();
    await page.getByRole("heading", { level: 1, name: "Review queues" }).waitFor();
    await closePage(page);
  },
);

test("the queue screens hold at phone width, by keyboard, in both themes", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const key = `phone_${suffix}`;
  await putFeedbackConfig(first.id, key, { type: "continuous", min: 0, max: 1 });
  const wideKey = `${"k".repeat(200)}_${suffix}`;
  await putFeedbackConfig(first.id, wideKey, { type: "continuous", min: 0, max: 1 });
  const runIds = await rootRunIds(first.id, 4);

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const queue = await queueWithItems(
      first.id,
      `phone_${theme}_${suffix}_${"long_name_".repeat(8)}`,
      [{ feedback_key: key, is_required: true }],
      theme === "paper" ? runIds.slice(0, 2) : runIds.slice(2, 4),
    );
    const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
    await page.goto(`${endpoint}/w/${first.id}/queues`);
    await page.getByRole("table", { name: "Review queues" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the list`);
    await shot(page, `queues-${theme}-360`);

    await page.goto(`${endpoint}/w/${first.id}/queues/${queue.id}`);
    await page.getByRole("table", { name: "Items" }).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the queue`);
    await shot(page, `queue-${theme}-360`);
    assert.ok(
      await page
        .getByRole("button", { name: /^Remove / })
        .first()
        .evaluate(
          (button) =>
            button.getBoundingClientRect().left >=
            button.closest('[role="cell"]').getBoundingClientRect().left,
        ),
      `${theme}: a row's Remove is whole inside its cell, focus ring included`,
    );

    // Worked by keyboard, with the focus ring showing.
    await page.getByRole("button", { name: "Edit" }).focus();
    assert.equal(
      await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
      "solid",
      `${theme}: the focus ring shows`,
    );
    await page.keyboard.press("Enter");
    const form = page.getByRole("form", { name: "Edit review queue" });
    await form.getByLabel("Name", { exact: true }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.tagName === "INPUT"),
      `${theme}: focus moves into the form`,
    );
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the form`);
    await shot(page, `queue-edit-${theme}-360`);
    await form.getByRole("button", { name: "Cancel" }).click();
    await until(
      () => page.evaluate(() => document.activeElement?.textContent === "Edit"),
      `${theme}: focus returns to Edit`,
    );

    const wide = await queueWithItems(
      first.id,
      `wide_${theme}_${suffix}`,
      [{ feedback_key: wideKey, description: "d".repeat(460) }],
      [],
    );
    await page.goto(`${endpoint}/w/${first.id}/queues/${wide.id}`);
    await page.getByRole("region", { name: "Rubric" }).getByText("d".repeat(460)).waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: a long rubric key stays on the page`);

    await page.evaluate(() => window.localStorage.setItem("orrery.reviewer", "ada"));
    await page.goto(`${endpoint}/w/${first.id}/queues/${queue.id}/review`);
    const review = page.getByRole("form", { name: "Review" });
    await review.getByLabel("Score (0 to 1)").waitFor();
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll on the review`);
    await shot(page, `review-${theme}-360`);

    // A number the browser cannot read reports an empty value: it must not count as no answer.
    await review.getByLabel("Score (0 to 1)").focus();
    await page.keyboard.type("1e");
    await review.getByRole("button", { name: "Submit" }).click();
    await review.getByText("Enter a number.").waitFor();

    await review.getByLabel("Score (0 to 1)").fill("0.5");
    await review.getByRole("button", { name: "Submit" }).focus();
    await page.keyboard.press("Enter");
    await page.getByText("Saved.").waitFor();
    // The item is held under the reviewer's name, so the submit must carry it too.
    const completed = await api(
      endpoint,
      `/annotation-queues/${queue.id}/items?status=completed`,
      { workspaceId: first.id },
    );
    assert.equal(completed.items[0]?.reviewed_by, "ada", `${theme}: the named reviewer is stored`);
    await until(
      () => page.evaluate(() => document.activeElement?.textContent === "Back to the queue"),
      `${theme}: focus goes to the control that stays`,
    );
    await closePage(page);
  }
});

test("Select sends runs to a dataset and a review queue, at phone width, by keyboard, in both themes", { skip }, async () => {
  const first = workspaces.find((item) => item.name !== "ui-e2e-second");
  const headers = { "content-type": "application/json", "x-workspace-id": first.id };

  for (const [theme, colorScheme] of [
    ["paper", "light"],
    ["night", "dark"],
  ]) {
    const created = await fetch(`${endpoint}/api/v1/datasets`, {
      method: "POST",
      headers,
      body: JSON.stringify({ name: `bulk_${theme}_${suffix}` }),
    });
    assert.equal(created.status, 201, await created.clone().text());
    const dataset = await created.json();
    const queue = await queueWithItems(first.id, `bulk_${theme}_${suffix}`, [], []);

    const page = await openPage(endpoint, { viewport: { width: 360, height: 780 }, colorScheme });
    await page.goto(`${endpoint}/w/${first.id}/p/${mainProjectId}/traces`);
    await traces(page).waitFor();
    assert.equal(await traces(page).getByRole("checkbox").count(), 0, `${theme}: calm by default`);

    const select = page.getByRole("button", { name: "Select", exact: true });
    await select.focus();
    await page.keyboard.press("Enter");
    assert.equal(await select.getAttribute("aria-pressed"), "true", `${theme}: pressed`);
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll with the column`);

    const boxes = traces(page).getByRole("checkbox");
    await boxes.first().waitFor();
    const size = await boxes.first().evaluate((box) => {
      const label = box.closest("label").getBoundingClientRect();
      return Math.min(label.width, label.height);
    });
    assert.ok(size >= 44, `${theme}: a checkbox has a 44 px target, not ${size}`);

    await boxes.nth(0).focus();
    await page.keyboard.press("Space");
    assert.equal(
      await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
      "solid",
      `${theme}: the focus ring shows on a checkbox`,
    );
    await boxes.nth(1).focus();
    await page.keyboard.press("Space");
    assert.match(page.url(), /\/traces/, `${theme}: a checkbox does not open its row`);
    await page.getByRole("main").getByText("2 selected").waitFor();
    await shot(page, `bulk-${theme}-360`);

    const addDataset = page.getByRole("button", { name: "Add to dataset", exact: true });
    await addDataset.focus();
    await page.keyboard.press("Enter");
    const datasetDialog = page.getByRole("dialog", { name: "Add to dataset" });
    await datasetDialog.getByRole("combobox", { name: "Dataset" }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.tagName === "SELECT"),
      `${theme}: the Dataset select opens with the focus`,
    );
    assert.equal(
      await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle),
      "solid",
      `${theme}: the focus ring shows on the Dataset select`,
    );
    await datasetDialog.getByLabel("Dataset").selectOption(dataset.id);
    assert.ok(await noSidewaysScroll(page), `${theme}: the dialog fits the phone`);
    await shot(page, `bulk-dataset-${theme}-360`);
    await datasetDialog.getByRole("button", { name: "Add to dataset" }).focus();
    await page.keyboard.press("Enter");
    await page.getByRole("link", { name: dataset.name }).waitFor();
    await until(
      () => page.evaluate(() => document.activeElement?.textContent === "Add to dataset"),
      `${theme}: focus returns to Add to dataset`,
    );
    await page.getByRole("main").getByText("0 selected").waitFor();
    const examples = await api(endpoint, `/datasets/${dataset.id}/examples?limit=10`, {
      workspaceId: first.id,
    });
    assert.equal(examples.items.length, 2, `${theme}: two examples landed`);
    assert.ok(
      examples.items.every((example) => example.source_run_id),
      `${theme}: each example names its run`,
    );

    const addQueue = page.getByRole("button", { name: "Add to review queue", exact: true });
    await addQueue.click();
    const queueDialog = page.getByRole("dialog", { name: "Add to review queue" });
    await queueDialog.getByLabel("At most").fill("3");
    await queueDialog.getByLabel("Review queue").selectOption(queue.id);
    await queueDialog.getByRole("button", { name: "Add to review queue" }).click();
    await page.getByRole("link", { name: queue.name }).waitFor();
    const items = await api(endpoint, `/annotation-queues/${queue.id}/items?limit=10`, {
      workspaceId: first.id,
    });
    assert.equal(items.items.length, 3, `${theme}: all matching took the limit`);
    assert.ok(await noSidewaysScroll(page), `${theme}: no sideways scroll with the note`);
    await shot(page, `bulk-done-${theme}-360`);
    await closePage(page);
  }
});
