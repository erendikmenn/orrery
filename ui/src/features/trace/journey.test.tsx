import { focusManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  PROJECT_ID,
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

type RunSkeleton = components["schemas"]["RunSkeleton"];

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const id = (last: string) => `00000000-0000-4000-8000-0000000000${last}`;
const ROOT = id("a0");
const PLAN = id("a1");
const SEARCH = id("a2");
const ANSWER = id("a3");
const at = (second: number) => `2026-11-07T11:58:0${second}.000000Z`;

const step = (
  stepId: string,
  name: string,
  depth: number,
  from: number,
  to: number,
  fields: Partial<RunSkeleton> = {},
) =>
  skeleton({
    id: stepId,
    name,
    depth,
    run_type: "chain",
    start_time: at(from),
    end_time: at(to),
    latency_ms: (to - from) * 1000,
    ...fields,
  });

/** An agent that asks its model, searches, and asks its model again. */
const agent = () => [
  step(ROOT, "support-agent", 0, 0, 6),
  step(PLAN, "claude", 1, 0, 2, { run_type: "llm" }),
  step(SEARCH, "web_search", 1, 2, 4, { run_type: "tool" }),
  step(ANSWER, "claude", 1, 4, 6, { run_type: "llm" }),
];

/** The same agent, with a search that fails and takes the whole trace down. */
const failing = () => [
  step(ROOT, "support-agent", 0, 0, 4, { status: "error" }),
  step(PLAN, "claude", 1, 0, 2, { run_type: "llm" }),
  step(SEARCH, "web_search", 1, 2, 4, { run_type: "tool", status: "error" }),
];

const PREVIEWS: Record<string, { inputs_preview?: string; outputs_preview?: string }> = {
  [ROOT]: { inputs_preview: '{"question":"Why?"}', outputs_preview: '{"answer":"Because."}' },
  [PLAN]: { outputs_preview: '{"output":"search first"}' },
  [SEARCH]: { inputs_preview: '{"query":"why"}', outputs_preview: '{"result":"3 hits"}' },
  [ANSWER]: { outputs_preview: '{"output":"Because."}' },
};

const routes = (runs: RunSkeleton[], extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /traces/{trace_id}": () => ({
      trace_id: TRACE_ID,
      ...ROOTED_TRACE,
      runs,
      run_count: runs.length,
      start_time: at(0),
      end_time: at(6),
    }),
    "GET /runs/{run_id}": (request) => {
      const runId = request.path.split("/").at(-1) as string;
      const known = runs.find((candidate) => candidate.id === runId);
      return {
        ...run({
          id: runId,
          trace_id: TRACE_ID,
          name: known?.name ?? null,
          run_type: known?.run_type ?? null,
          status: known?.status ?? "success",
        }),
        inputs: { offloaded: false, value: { question: "Why?" } },
        outputs: { offloaded: false, value: { answer: "Because." } },
      };
    },
    "POST /runs/query": () => ({
      items: runs.map((item) =>
        run({ id: item.id, trace_id: TRACE_ID, name: item.name, ...PREVIEWS[item.id] }),
      ),
      next_cursor: null,
    }),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    ...extra,
  }) satisfies FakeRoutes;

const flow = () => screen.findByRole("region", { name: "Flow" });
const panel = () => screen.findByRole("complementary", { name: "Step detail" });
const playback = () => screen.getByRole("group", { name: "Playback" });
const press = (name: string, within_: HTMLElement = playback()) =>
  fireEvent.click(within(within_).getByRole("button", { name }));
const stepOf = (router: { state: { location: { search: unknown } } }) =>
  (router.state.location.search as { step?: string }).step;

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
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("the flow of a trace", () => {
  it("draws the request, one card for each place, and the answer, with what each said", async () => {
    renderApp(TRACE, routes(agent()));
    const picture = await flow();
    expect(await within(picture).findByText("Why?")).toBeTruthy();
    // The model was asked twice in one place, and the last call speaks for it.
    const model = within(picture).getByRole("link", { name: "claude, llm, call 2 of 2, 2.00 s" });
    expect(model.getAttribute("href")).toBe(`${TRACE}?step=${ANSWER}`);
    expect(within(picture).getByText("llm ×2")).toBeTruthy();
    expect(within(picture).getByRole("link", { name: "web_search, tool, 2.00 s" })).toBeTruthy();
    expect(within(picture).getByText("3 hits")).toBeTruthy();
    expect(within(picture).getByRole("link", { name: "Answer of support-agent" })).toBeTruthy();
  });

  it("says where it broke, in words, and opens on that step", async () => {
    renderApp(TRACE, routes(failing()));
    const picture = await flow();
    const broken = within(picture).getByRole("link", {
      name: "web_search, tool, broke here, error",
    });
    expect(broken.getAttribute("aria-current")).toBe("true");
    expect(
      within(picture).getByRole("link", { name: "Answer of support-agent, error" }),
    ).toBeTruthy();
    expect(await within(await panel()).findByRole("heading", { name: "web_search" })).toBeTruthy();
  });

  it("keeps the picture when what each step said cannot be read", async () => {
    renderApp(
      TRACE,
      routes(agent(), { "POST /runs/query": () => new ApiFailure(400, "invalid", "no") }),
    );
    const picture = await flow();
    expect(await within(picture).findByText(/What each one said could not be read/)).toBeTruthy();
    expect(within(picture).getByRole("link", { name: /^web_search/ })).toBeTruthy();
  });

  it("opens a step inside a step, and closes it again", async () => {
    const nested = [
      step(ROOT, "manager", 0, 0, 6),
      step(PLAN, "researcher", 1, 0, 6),
      step(SEARCH, "web_search", 2, 1, 4, { run_type: "tool" }),
    ];
    renderApp(TRACE, routes(nested));
    const picture = await flow();
    expect(within(picture).getByRole("link", { name: /^web_search/ })).toBeTruthy();
    press("Close researcher", picture);
    expect(within(picture).queryByRole("link", { name: /^web_search/ })).toBeNull();
    press("Open researcher, 1 inside", picture);
    expect(within(picture).getByRole("link", { name: /^web_search/ })).toBeTruthy();
  });
});

describe("playing a trace back", () => {
  it("goes through what started and ended, then rests on the answer", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: ["setTimeout", "clearTimeout"] });
    const { router } = renderApp(TRACE, routes(agent()));
    const picture = await flow();
    await within(picture).findByText("Why?");
    press("Replay");
    expect(within(playback()).getByText("support-agent started")).toBeTruthy();
    const waiting = within(picture).getByRole("link", { name: "web_search, tool, waiting" });
    expect(waiting).toBeTruthy();
    expect(within(picture).queryByText("3 hits")).toBeNull();
    // While it plays, no step is opened: that would read each of them from the server.
    expect(stepOf(router)).toBeUndefined();

    for (let moment = 0; moment < 9; moment += 1) {
      await act(() => vi.advanceTimersByTimeAsync(1000));
    }
    expect(within(playback()).getByText("support-agent returned")).toBeTruthy();
    expect(within(playback()).getByRole("button", { name: "Play" })).toBeTruthy();
    await waitFor(() => expect(stepOf(router)).toBe(ROOT));
  });

  it("steps from moment to moment, shows it in the waterfall, and opens the step", async () => {
    const { router } = renderApp(TRACE, routes(agent()));
    await flow();
    expect(document.querySelector("[data-playhead]")).toBeNull();
    press("Next");
    press("Next");
    press("Next");
    expect(within(playback()).getByText("claude returned")).toBeTruthy();
    expect(within(playback()).getByText("2.00 s")).toBeTruthy();
    const head = document.querySelector<HTMLElement>("[data-playhead]");
    expect(Number.parseFloat(head?.style.left ?? "")).toBeCloseTo(100 / 3, 1);
    await waitFor(() => expect(stepOf(router)).toBe(PLAN));

    press("Show all");
    expect(document.querySelector("[data-playhead]")).toBeNull();
    expect(within(playback()).getByRole("button", { name: "Replay" })).toBe(document.activeElement);
  });

  it("goes straight to the failure", async () => {
    const { router } = renderApp(TRACE, routes(failing()));
    await flow();
    press("Go to the failure");
    expect(within(playback()).getByText("web_search failed")).toBeTruthy();
    await waitFor(() => expect(stepOf(router)).toBe(SEARCH));
  });
});

describe("going on from a step", () => {
  it("leads from the trace that failed to the step it broke in", async () => {
    const { router } = renderApp(`${TRACE}?step=${ROOT}`, routes(failing()));
    const aside = await panel();
    expect(await within(aside).findByText("Broke in web_search")).toBeTruthy();
    fireEvent.click(within(aside).getByRole("link", { name: "Go there" }));
    await waitFor(() => expect(stepOf(router)).toBe(SEARCH));
    expect(within(aside).queryByText("Broke in web_search")).toBeNull();
  });

  it("goes from one call of a place to the next", async () => {
    const { router } = renderApp(`${TRACE}?step=${PLAN}`, routes(agent()));
    const aside = await panel();
    const calls = await within(aside).findByRole("navigation", { name: "Calls of this step" });
    expect(within(calls).getByText("Call 1 of 2")).toBeTruthy();
    expect(within(calls).queryByRole("link", { name: "Previous" })).toBeNull();
    fireEvent.click(within(calls).getByRole("link", { name: "Next" }));
    await waitFor(() => expect(stepOf(router)).toBe(ANSWER));
    expect(await within(aside).findByText("Call 2 of 2")).toBeTruthy();
  });
});

describe("a payload to read", () => {
  it("shows its text, and its JSON on request", async () => {
    renderApp(TRACE, routes(agent()));
    const aside = await panel();
    expect(await within(aside).findByText("Because.")).toBeTruthy();
    const toggle = within(aside).getByRole("button", { name: "Output as JSON" });
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(toggle);
    expect(within(aside).queryByText("Because.")).toBeNull();
    expect(within(aside).getByText(/"answer"/)).toBeTruthy();
  });
});
