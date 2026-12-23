import { focusManager } from "@tanstack/react-query";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRequest, type FakeRoutes, RawBody } from "../../test/fake-api.ts";
import {
  ROOTED_TRACE,
  TRACE_ID,
  WORKSPACE_ID,
  project,
  run,
  skeleton,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type Replay = components["schemas"]["Replay"];
type RunSummary = components["schemas"]["RunSummary"];
type Skeleton = components["schemas"]["RunSkeleton"];

const id = (last: string) => `00000000-0000-4000-8000-0000000000${last}`;
const ASK = id("a1");
const SEARCH = id("a2");
const EMAIL = id("a3");
const REPLAYS = id("b0");
const REPLAY = id("d1");
const NEW_TRACE = id("e1");
const OLD_TRACE = id("e9");
const MAKE = "POST /replays";
const BASE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const PAGE = `${BASE}/replays/${REPLAY}`;

const at = (seconds: number) => `2026-11-07T11:58:${String(seconds).padStart(2, "0")}.000000Z`;

/** An agent that asks its model, searches and writes an e-mail. */
const ORIGINAL: Skeleton[] = [
  skeleton({ id: TRACE_ID, name: "answer", run_type: "chain", start_time: at(0) }),
  skeleton({ id: ASK, name: "ChatOpenAI", run_type: "llm", depth: 1, start_time: at(1) }),
  skeleton({ id: SEARCH, name: "search", run_type: "tool", depth: 1, start_time: at(2) }),
  skeleton({ id: EMAIL, name: "send_email", run_type: "tool", depth: 1, start_time: at(3) }),
];
const [NEW_ASK, NEW_SEARCH, NEW_EMAIL] = [id("e2"), id("e3"), id("e4")];
const REPLAYED: Skeleton[] = [
  skeleton({ id: NEW_TRACE, name: "answer", run_type: "chain", start_time: at(20) }),
  skeleton({ id: NEW_ASK, name: "ChatOpenAI", run_type: "llm", depth: 1, start_time: at(21) }),
  skeleton({ id: NEW_SEARCH, name: "search", run_type: "tool", depth: 1, start_time: at(22) }),
  skeleton({ id: NEW_EMAIL, name: "send_email", run_type: "tool", depth: 1, start_time: at(23) }),
];
const MARKS: Record<string, Record<string, string>> = {
  [NEW_TRACE]: { orrery_replay: "ran", orrery_replay_id: REPLAY },
  [NEW_ASK]: { orrery_replay: "recorded" },
  [NEW_SEARCH]: { orrery_replay: "edited" },
  [NEW_EMAIL]: { orrery_replay: "ran" },
};

const replay = (fields: Partial<Replay> = {}): Replay => ({
  id: REPLAY,
  trace_id: TRACE_ID,
  run_id: SEARCH,
  edited: "outputs",
  project_id: REPLAYS,
  project_name: "shop replays",
  created_at: "2026-11-07T11:59:00.000000Z",
  inputs: null,
  outputs: { output: "sunny" },
  ...fields,
});

const STEPS: Record<string, { fields: Partial<RunSummary>; inputs: unknown; outputs: unknown }> = {
  [TRACE_ID]: {
    fields: { name: "answer", run_type: "chain" },
    inputs: { question: "Weather?" },
    outputs: { output: "It rains." },
  },
  [ASK]: {
    fields: { name: "ChatOpenAI", run_type: "llm", parent_run_id: TRACE_ID },
    inputs: { model: "m", messages: [{ role: "user", content: "Weather?" }], temperature: 0 },
    outputs: {
      object: "chat.completion",
      choices: [{ index: 0, message: { role: "assistant", content: "Let me look." } }],
    },
  },
  [SEARCH]: {
    fields: { name: "search", run_type: "tool", parent_run_id: TRACE_ID },
    inputs: { city: "Izmir", days: 2 },
    outputs: { output: "rain" },
  },
  [NEW_TRACE]: {
    fields: { name: "answer", run_type: "chain", trace_id: NEW_TRACE },
    inputs: { question: "Weather?" },
    outputs: { output: "The sun shines." },
  },
};

function detail(request: FakeRequest) {
  const runId = request.path.split("/")[2] ?? "";
  const step = STEPS[runId];
  return {
    ...run({
      id: runId,
      trace_id: TRACE_ID,
      metadata: { ls_method: "traceable" },
      ...step?.fields,
    }),
    inputs: { offloaded: false, value: step?.inputs },
    outputs: { offloaded: false, value: step?.outputs },
  };
}

const asksForReplay = (request: FakeRequest) =>
  (request.body as { filter?: { op?: string } }).filter?.op === "metadata";

/** What `queryRuns` says: of a replay its roots, of a trace each step with its previews. */
const query =
  (roots: string[], marks = MARKS) =>
  (request: FakeRequest) => {
    if (asksForReplay(request)) {
      return {
        items: roots.map((trace, index) =>
          run({ id: trace, trace_id: trace, start_time: at(50 - index), metadata: marks[trace] }),
        ),
        next_cursor: null,
      };
    }
    const { filter } = request.body as { filter: { value: string } };
    const tree = filter.value === TRACE_ID ? ORIGINAL : REPLAYED;
    return {
      items: tree.map((step) =>
        run({
          id: step.id,
          trace_id: filter.value,
          metadata: marks[step.id] ?? {},
          inputs_preview: JSON.stringify({ text: `given to ${step.name}` }),
          outputs_preview: JSON.stringify({ text: `from ${step.name} ${step.id.slice(-2)}` }),
        }),
      ),
      next_cursor: null,
    };
  };

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /traces/{trace_id}": (request) => {
      const isNew = !request.path.endsWith(TRACE_ID);
      return {
        trace_id: isNew ? NEW_TRACE : TRACE_ID,
        ...ROOTED_TRACE,
        head_run_id: isNew ? NEW_TRACE : TRACE_ID,
        runs: isNew ? REPLAYED : ORIGINAL,
        run_count: 4,
        total_tokens: isNew ? 40 : 90,
      };
    },
    "GET /runs/{run_id}": detail,
    "POST /runs/query": query([]),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    "GET /replays": () => ({ items: [], next_cursor: null }),
    "GET /replays/{replay_id}": () => replay(),
    [MAKE]: () => replay(),
    ...extra,
  }) as FakeRoutes;

const press = (name: string, box: HTMLElement) =>
  fireEvent.click(within(box).getByRole("button", { name }));
const region = (name: string) => screen.findByRole("region", { name }, { timeout: 3000 });
const panel = () => screen.findByRole("complementary", { name: "Step detail" });
const opener = async () =>
  within(await panel()).findByRole(
    "button",
    { name: "Run the agent from here" },
    { timeout: 3000 },
  );
const form = async () => {
  fireEvent.click(await opener());
  return screen.findByRole("form", { name: "Run the agent from here" });
};
const command = async () => (await screen.findByRole("group", { name: "Command" })).textContent;
let restoreSize: () => void;

beforeEach(() => {
  clearApiKey();
  window.sessionStorage.clear();
  window.localStorage.clear();
  restoreSize = giveElementsASize(1360, 860);
  focusManager.setFocused(true);
});

afterEach(() => {
  restoreSize();
  vi.unstubAllGlobals();
});

describe("a step to run the agent from", () => {
  it("sends a tool's new result, and leads to the command", async () => {
    const { api, router } = renderApp(`${BASE}?step=${SEARCH}`, routes());
    const box = await form();
    fireEvent.change(within(box).getByLabelText("output"), { target: { value: "sunny" } });
    press("Get the command", box);
    await waitFor(() => expect(router.state.location.pathname).toBe(PAGE));
    expect(api.requestsTo(MAKE)[0]?.body).toEqual({
      trace_id: TRACE_ID,
      run_id: SEARCH,
      outputs: { output: "sunny" },
    });
    expect(await command()).toBe(`orrery-replay ${REPLAY} my_agent:answer`);
  });

  it("starts a model step with its messages, and takes its answer too", async () => {
    const { api } = renderApp(`${BASE}?step=${ASK}`, routes());
    const box = await form();
    expect((within(box).getByLabelText("user") as HTMLTextAreaElement).value).toBe("Weather?");
    fireEvent.click(screen.getByLabelText("What came out of it"));
    const answer = await screen.findByLabelText("assistant");
    fireEvent.change(answer, { target: { value: "It is sunny." } });
    press("Get the command", screen.getByRole("form", { name: "Run the agent from here" }));
    await waitFor(() => expect(api.requestsTo(MAKE)).toHaveLength(1));
    expect(api.requestsTo(MAKE)[0]?.body).toEqual({
      trace_id: TRACE_ID,
      run_id: ASK,
      outputs: {
        object: "chat.completion",
        choices: [{ index: 0, message: { role: "assistant", content: "It is sunny." } }],
      },
    });
  });

  it("takes JSON, keeps its digits, and says what is wrong with it", async () => {
    const { api } = renderApp(`${BASE}?step=${SEARCH}`, routes());
    await form();
    fireEvent.click(screen.getByLabelText("What it was given"));
    const text = (await screen.findByLabelText("Input as JSON")) as HTMLTextAreaElement;
    expect(JSON.parse(text.value)).toEqual({ city: "Izmir", days: 2 });
    const box = screen.getByRole("form", { name: "Run the agent from here" });
    fireEvent.change(text, { target: { value: '{"city": }' } });
    press("Get the command", box);
    expect((await within(box).findByRole("alert")).textContent).toMatch(/^Line 1, column 10/);
    expect(api.requestsTo(MAKE)).toHaveLength(0);
    fireEvent.change(text, { target: { value: '{"days": 12345678901234567890}' } });
    expect(within(box).queryByRole("alert")).toBeNull();
    press("Get the command", box);
    await waitFor(() => expect(api.requestsTo(MAKE)).toHaveLength(1));
    expect(api.requestsTo(MAKE)[0]?.rawBody).toContain('"inputs":{"days": 12345678901234567890}');
  });

  it("keeps what was typed when orrery refuses it, and gives the keyboard back", async () => {
    renderApp(
      `${BASE}?step=${SEARCH}`,
      routes({ [MAKE]: () => new ApiFailure(409, "conflict", "the trace is being deleted") }),
    );
    const box = await form();
    fireEvent.change(within(box).getByLabelText("output"), { target: { value: "sunny" } });
    press("Get the command", box);
    expect(await within(box).findByText("the trace is being deleted")).toBeTruthy();
    expect((within(box).getByLabelText("output") as HTMLTextAreaElement).value).toBe("sunny");
    press("Close", box);
    expect(document.activeElement).toBe(await opener());
  });

  it("does not take another answer for one the agent read as a stream", async () => {
    renderApp(
      `${BASE}?step=${ASK}`,
      routes({
        "GET /runs/{run_id}": (request) => ({
          ...detail(request),
          inputs: { offloaded: false, value: { messages: [], stream: true } },
        }),
      }),
    );
    fireEvent.click(await opener());
    fireEvent.click(await screen.findByLabelText("What came out of it"));
    expect(await screen.findByText(/read this answer as a stream/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Get the command" })).toBeNull();
  });

  it("reads a long result when it is asked to", async () => {
    const { api } = renderApp(
      `${BASE}?step=${SEARCH}`,
      routes({
        "GET /runs/{run_id}": (request) => ({
          ...detail(request),
          outputs: { offloaded: true, preview: '{"output":"ra', size_bytes: 90_000 },
        }),
        "GET /runs/{run_id}/payloads/{field}": () => new RawBody('{"output":"rain, at length"}'),
      }),
    );
    await opener();
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(0);
    const box = await form();
    expect((within(box).getByLabelText("output") as HTMLTextAreaElement).value).toBe(
      "rain, at length",
    );
  });

  it("is not offered where the helper cannot run the agent, but old replays are", async () => {
    renderApp(
      BASE,
      routes({
        "GET /runs/{run_id}": (request) => ({ ...detail(request), metadata: {} }),
        "GET /replays": () => ({ items: [replay()], next_cursor: null }),
      }),
    );
    const link = await within(await panel()).findByRole(
      "link",
      { name: /^With another output/ },
      { timeout: 3000 },
    );
    expect(link.getAttribute("href")).toBe(PAGE);
    expect(screen.queryByRole("button", { name: "Run the agent from here" })).toBeNull();
  });
});

describe("a replay", () => {
  it("writes the command from what is ticked, with nothing ticked at first", async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    renderApp(PAGE, routes());
    const box = await region("Run the agent");
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Replay from search");
    const boxes = within(box).getAllByRole("checkbox") as HTMLInputElement[];
    expect(boxes.map((item) => item.checked)).toEqual([false, false]);
    fireEvent.click(within(box).getByLabelText("send_email"));
    fireEvent.change(within(box).getByLabelText(/^Where your agent starts/), {
      target: { value: "shop.agent:answer" },
    });
    press("Copy the command", box);
    expect(await within(box).findByText("Copied.")).toBeTruthy();
    const expected = `orrery-replay ${REPLAY} shop.agent:answer --allow=send_email`;
    expect(writeText).toHaveBeenCalledWith(expected);
    expect(await command()).toBe(expected);
    expect(await screen.findByText(/^Waiting for the agent/)).toBeTruthy();
  });

  it("shows a trace that arrives beside the original, final answers first", async () => {
    let arrived = false;
    const { api } = renderApp(
      PAGE,
      routes({ "POST /runs/query": (request) => query(arrived ? [NEW_TRACE] : [])(request) }),
    );
    await screen.findByText(/^Waiting for the agent/);
    arrived = true;
    const end = await screen.findByRole("region", { name: "Final answers" }, { timeout: 6000 });
    expect(await within(end).findByText("It rains.")).toBeTruthy();
    expect(await within(end).findByText("The sun shines.")).toBeTruthy();
    expect(within(end).getByText("3.10 s · 90 tokens")).toBeTruthy();
    expect(within(end).getByText("3.10 s · 40 tokens for what ran again")).toBeTruthy();
    const roots = api.requestsTo("POST /runs/query").find(asksForReplay)?.body;
    expect(roots).toMatchObject({
      project_ids: [REPLAYS],
      root_only: true,
      filter: { key: "orrery_replay_id", value: REPLAY },
    });

    const before = within(await region("Original steps"));
    const after = within(await region("Steps of the replay"));
    const names = (side: typeof before) =>
      side.getAllByRole("link").map((link) => link.getAttribute("href")?.split("step=")[1]);
    // The model call before the search is not what changed, so neither side shows it.
    expect(names(before)).toEqual([SEARCH, EMAIL]);
    await waitFor(() => expect(names(after)).toEqual([NEW_SEARCH, NEW_EMAIL]));
    expect(after.getByText("changed")).toBeTruthy();
    expect(after.getByText("ran")).toBeTruthy();
    expect(after.getByText("from send_email e4")).toBeTruthy();
    expect(await region("Run the agent again")).toBeTruthy();
  }, 10_000);

  it("takes a verdict on the new answer", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /runs/query": query([NEW_TRACE]),
        "POST /feedback": (request) => request.body as components["schemas"]["Feedback"],
      }),
    );
    const verdict = await region("Your verdict");
    await waitFor(() =>
      expect(within(verdict).getByRole("button", { name: "Yes" }).ariaDisabled).not.toBe("true"),
    );
    press("Yes", verdict);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({
      run_id: NEW_TRACE,
      trace_id: NEW_TRACE,
      score: 1,
    });
  });

  it("says where it stopped and why, and offers the tool it stopped at", async () => {
    const [root, ask, search] = REPLAYED;
    const stopped = skeleton({
      ...REPLAYED[3],
      name: "refund",
    });
    renderApp(
      PAGE,
      routes({
        "GET /traces/{trace_id}": (request) => {
          const isNew = !request.path.endsWith(TRACE_ID);
          return {
            trace_id: isNew ? NEW_TRACE : TRACE_ID,
            ...ROOTED_TRACE,
            runs: isNew ? ([root, ask, search, stopped] as Skeleton[]) : ORIGINAL,
            run_count: 4,
          };
        },
        "POST /runs/query": query([NEW_TRACE], {
          ...MARKS,
          [NEW_EMAIL]: {
            orrery_replay: "stopped",
            orrery_replay_reason: "it needs a yes to run (--allow refund)",
          },
        }),
      }),
    );
    const alert = await screen.findByRole("alert", {}, { timeout: 3000 });
    expect(alert.textContent).toBe(
      "It stopped at refund: it needs a yes to run (--allow refund). To let it run, tick it below and run the command again.",
    );
    const steps = within(await region("Steps of the replay"));
    expect(steps.getByText("stopped here")).toBeTruthy();
    // It never ran, so nothing came out of it.
    expect(steps.queryByText("from send_email e4")).toBeNull();
    // The new trace has no answer to judge.
    expect(screen.queryByRole("region", { name: "Your verdict" })).toBeNull();
    fireEvent.click(await screen.findByLabelText("refund"));
    expect(await command()).toMatch(/ --allow=refund$/);
  });

  it("shows the newest of several runs, and another when it is picked", async () => {
    const { router } = renderApp(
      PAGE,
      routes({ "POST /runs/query": query([NEW_TRACE, OLD_TRACE]) }),
    );
    const picker = (await screen.findByLabelText(
      "Which run of the agent",
      {},
      { timeout: 3000 },
    )) as HTMLSelectElement;
    expect(picker.value).toBe(NEW_TRACE);
    fireEvent.change(picker, { target: { value: OLD_TRACE } });
    await waitFor(() => expect(router.state.location.search).toEqual({ run: OLD_TRACE }));
    expect(
      ((await screen.findByLabelText("Which run of the agent")) as HTMLSelectElement).value,
    ).toBe(OLD_TRACE);
  });

  it("gives no command once the project it writes to is gone", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /replays/{replay_id}": () => replay({ project_id: null, project_name: null }),
      }),
    );
    expect(await screen.findByText(/was deleted, so the agent cannot be run/)).toBeTruthy();
    expect(screen.queryByRole("group", { name: "Command" })).toBeNull();
    expect(api.requestsTo("POST /runs/query").some(asksForReplay)).toBe(false);
  });

  it("does not put a name into the command that a terminal would act on", async () => {
    const hostile = "x\u001b[201~\nrm -rf ~";
    renderApp(
      PAGE,
      routes({
        "GET /traces/{trace_id}": () => ({
          trace_id: TRACE_ID,
          ...ROOTED_TRACE,
          runs: [...ORIGINAL.slice(0, 3), skeleton({ ...ORIGINAL[3], name: hostile })],
          run_count: 4,
        }),
      }),
    );
    const box = await region("Run the agent");
    const [, ticked] = within(box).getAllByRole("checkbox") as HTMLInputElement[];
    expect(ticked?.disabled).toBe(true);
    expect(within(box).getByText(/characters a command cannot hold/)).toBeTruthy();
  });

  it("says when it is not there", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /replays/{replay_id}": () => new ApiFailure(404, "not_found", "no such replay"),
      }),
    );
    expect(await screen.findByText("no such replay", {}, { timeout: 3000 })).toBeTruthy();
  });
});
