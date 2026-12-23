// An agent run again from a step that was changed on the trace page, in a real browser
// against a real orrery. The command the page gives is run as it is written, by a shell, with
// a small Python agent; the model is a server local to the test. What the tools did is
// counted in a file, not read from the trace. scripts/ui-e2e.sh starts all of it and sets the
// variables; without them the tests are skipped.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import { chromium } from "playwright-core";

const endpoint = process.env.ORRERY_UI_E2E_ENDPOINT;
const shots = process.env.ORRERY_UI_E2E_SHOTS;
const skip = endpoint ? false : "ORRERY_UI_E2E_ENDPOINT is not set; run `just ui-e2e`";
const python = join(dirname(fileURLToPath(import.meta.url)), "../../../python");
const run = promisify(execFile);
const projectName = `replay-${randomUUID().slice(0, 8)}`;

const AGENT = `
import json, os

from langsmith import traceable
from langsmith.wrappers import wrap_openai
from openai import OpenAI

openai = wrap_openai(OpenAI(base_url=os.environ["MODEL_URL"], api_key="none", max_retries=0))


def did(*what):
    with open("effects.jsonl", "a") as effects:
        effects.write(json.dumps(what) + "\\n")


@traceable(run_type="tool")
def search(query: str) -> dict:
    did("search", query)
    return {"order": query, "state": "late"}


@traceable(run_type="tool", name="send e-mail")
def send_email(text: str) -> str:
    did("send e-mail", text)
    return "sent"


TOOLS = {"search": search, "send_email": send_email}


@traceable
def answer(question: str) -> str:
    messages = [{"role": "user", "content": question}]
    while True:
        said = openai.chat.completions.create(model="fake-1", messages=messages).choices[0].message
        if not said.tool_calls:
            return said.content
        messages.append(said.model_dump(exclude_none=True))
        for call in said.tool_calls:
            result = TOOLS[call.function.name](**json.loads(call.function.arguments))
            messages.append(
                {"role": "tool", "tool_call_id": call.id, "content": json.dumps(result)}
            )
`;

const made = {};
let browser;
let model;
let folder;
let env;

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

async function call(path, body) {
  const response = await fetch(`${endpoint}/api/v1${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: {
      "content-type": "application/json",
      ...(made.workspaceId ? { "x-workspace-id": made.workspaceId } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  assert.ok(response.ok, `${path}: ${response.status} ${text}`);
  return JSON.parse(text);
}

/** Looks the order up, writes to the customer, then says what it wrote. */
function nextAnswer(messages) {
  const results = messages.filter(({ role }) => role === "tool").map(({ content }) => content);
  const calls = (name, args) => ({
    role: "assistant",
    content: null,
    tool_calls: [
      { id: `call_${name}`, type: "function", function: { name, arguments: JSON.stringify(args) } },
    ],
  });
  if (results.length === 0) {
    return calls("search", { query: "order 7" });
  }
  const { order, state } = JSON.parse(results[0]);
  const text = `Your ${order} is ${state}.`;
  return results.length === 1
    ? calls("send_email", { text })
    : { role: "assistant", content: `I wrote: ${text}` };
}

async function startModel() {
  const asked = [];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => {
      body += chunk;
    });
    request.on("end", () => {
      const { messages } = JSON.parse(body);
      asked.push(messages);
      response.writeHead(200, { "content-type": "application/json" });
      response.end(
        JSON.stringify({
          id: "chatcmpl-1",
          object: "chat.completion",
          created: 1,
          model: "fake-1",
          choices: [{ index: 0, finish_reason: "stop", message: nextAnswer(messages) }],
          usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 },
        }),
      );
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, asked, url: `http://127.0.0.1:${server.address().port}/v1` };
}

/** What the tools did since this was last asked. */
function effects() {
  const path = join(folder, "effects.jsonl");
  const lines = existsSync(path) ? readFileSync(path, "utf8").trim().split("\n") : [];
  rmSync(path, { force: true });
  return lines.map((line) => JSON.parse(line));
}

/** Runs a command as a reader would paste it, and says how it ended. */
async function shell(command) {
  try {
    const { stdout, stderr } = await run("sh", ["-c", command], {
      cwd: folder,
      env,
      timeout: 60_000,
    });
    return { code: 0, stdout, stderr };
  } catch (error) {
    return { code: error.code, stdout: error.stdout, stderr: error.stderr };
  }
}

before(async () => {
  if (skip) {
    return;
  }
  made.workspaceId = (await call("/workspaces", { name: projectName })).id;
  model = await startModel();
  folder = mkdtempSync(join(tmpdir(), "orrery-replay-"));
  writeFileSync(join(folder, "shop.py"), AGENT);
  const { stdout } = await run("uv", [
    ...["run", "--directory", python, "--locked", "--quiet"],
    ...["python", "-c", "import sys; print(sys.executable)"],
  ]);
  env = {
    PATH: [dirname(stdout.trim()), process.env.PATH].join(delimiter),
    HOME: folder,
    LANGSMITH_ENDPOINT: `${endpoint}/langsmith`,
    LANGSMITH_WORKSPACE_ID: made.workspaceId,
    LANGSMITH_PROJECT: projectName,
    LANGSMITH_TRACING: "true",
    MODEL_URL: model.url,
  };
  const first = await shell(`python -c "import shop; print(shop.answer('Where is my order?'))"`);
  assert.equal(first.stdout, "I wrote: Your order 7 is late.\n", first.stderr);
  assert.deepEqual(effects(), [
    ["search", "order 7"],
    ["send e-mail", "Your order 7 is late."],
  ]);
  made.trace = await until(async () => {
    const [project] = (await call(`/projects?name_contains=${projectName}`)).items;
    const now = Date.now();
    const page = await call("/runs/query", {
      project_ids: [project.id],
      time_range: {
        from: new Date(now - 600_000).toISOString(),
        to: new Date(now + 600_000).toISOString(),
      },
      root_only: true,
    });
    const [root] = page.items;
    const trace = root && (await call(`/traces/${root.trace_id}`));
    return trace?.run_count === 6 && trace.runs.every(({ status }) => status === "success") && trace;
  }, "the agent's trace is stored");
  browser = await chromium.launch({ executablePath: process.env.ORRERY_UI_E2E_CHROMIUM });
});

after(async () => {
  await browser?.close();
  model?.server.close();
  if (folder) {
    rmSync(folder, { recursive: true, force: true });
  }
});

const press = (scope, name) => scope.getByRole("button", { name, exact: true }).click();
const region = (page, name) => page.getByRole("region", { name, exact: true });
const command = (page) => page.getByRole("group", { name: "Command" }).innerText();
const shot = (page, name) =>
  shots ? page.screenshot({ path: join(shots, `${name}.png`), fullPage: true }) : undefined;

/** The trace page on one step, with the form open. */
async function openForm(name) {
  const context = await browser.newContext({ viewport: { width: 1360, height: 900 } });
  const page = await context.newPage();
  page.problems = [];
  page.on("pageerror", (error) => page.problems.push(error.message));
  const step = made.trace.runs.find((entry) => entry.name === name);
  await page.goto(
    `${endpoint}/w/${made.workspaceId}/traces/${made.trace.trace_id}?step=${step.id}`,
  );
  await press(page, "Run the agent from here");
  return page;
}

async function closePage(page) {
  const { problems } = page;
  await page.context().close();
  assert.deepEqual(problems, []);
}

const holdsSideways = (page) =>
  page.evaluate(
    () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
  );

test("a changed result stops at the tool nobody allowed, then runs to the end", { skip }, async () => {
  const page = await openForm("search");
  await page.getByLabel("Output as JSON").fill('{"order": "order 7", "state": "delivered"}');
  await shot(page, "replay-edit");
  await press(page, "Get the command");
  await page.getByText(/^Waiting for the agent/).waitFor();
  await page.getByLabel(/^Where your agent starts/).fill("shop:answer");
  const unallowed = await command(page);
  assert.match(unallowed, /^orrery-replay [0-9a-f-]{36} shop:answer$/);
  assert.deepEqual(effects(), []);
  model.asked.length = 0;

  const stopped = await shell(unallowed);
  assert.equal(stopped.code, 3, stopped.stderr);
  assert.deepEqual(effects(), []);
  // The first answer came from the trace, so only the one after the change was paid for.
  assert.equal(model.asked.length, 1);
  await page.getByText("It stopped at send e-mail").waitFor();
  await shot(page, "replay-stopped");

  await page.getByLabel("send e-mail").check();
  const allowed = await command(page);
  assert.equal(allowed, `${unallowed} --allow='send e-mail'`);
  const done = await shell(allowed);
  assert.equal(done.code, 0, done.stderr);
  assert.equal(done.stdout, "I wrote: Your order 7 is delivered.\n");
  assert.deepEqual(effects(), [["send e-mail", "Your order 7 is delivered."]]);

  // The page finds the second run by itself, and puts it beside the original.
  const end = region(page, "Final answers");
  await region(end, "Replay").getByText("I wrote: Your order 7 is delivered.").waitFor();
  await region(end, "Original").getByText("I wrote: Your order 7 is late.").waitFor();
  const steps = region(page, "Steps of the replay");
  await steps.getByRole("link", { name: /^search.*changed/s }).waitFor();
  await steps.getByRole("link", { name: /^send e-mail.*ran/s }).waitFor();
  assert.equal(await steps.getByRole("link").count(), 4);
  assert.equal(await region(page, "Original steps").getByRole("link").count(), 4);
  assert.equal(await page.getByLabel("Which run of the agent").locator("option").count(), 2);
  await shot(page, "replay-beside");
  await page.setViewportSize({ width: 360, height: 780 });
  assert.ok(await holdsSideways(page), "the page scrolls sideways at 360 px");
  await shot(page, "replay-beside-narrow");

  // The original's project saw none of it, and its trace is as it was.
  const { items } = await call(`/projects?name_contains=${projectName}`);
  assert.deepEqual(items.map(({ name }) => name).toSorted(), [projectName, `${projectName} replays`]);
  assert.equal((await call(`/traces/${made.trace.trace_id}`)).run_count, 6);
  await closePage(page);
});

test("a model's answer is changed in what it calls its tool with", { skip }, async () => {
  const page = await openForm("ChatOpenAI");
  await page.getByLabel("What came out of it").check();
  await page.getByLabel("assistant calls search").fill('{"query": "order 8"}');
  await press(page, "Get the command");
  await page.getByLabel(/^Where your agent starts/).fill("shop:answer");
  await page.getByLabel("search").check();
  await page.getByLabel("send e-mail").check();
  effects();
  const done = await shell(await command(page));
  assert.equal(done.code, 0, done.stderr);
  assert.deepEqual(effects(), [
    ["search", "order 8"],
    ["send e-mail", "Your order 8 is late."],
  ]);
  await region(page, "Replay").getByText("I wrote: Your order 8 is late.").waitFor();

  // The step keeps a way back to what was made from it.
  await page.getByRole("link", { name: "The trace", exact: true }).click();
  await page.getByRole("link", { name: /^With another output/ }).waitFor();
  await closePage(page);
});
