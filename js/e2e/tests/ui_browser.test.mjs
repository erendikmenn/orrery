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
