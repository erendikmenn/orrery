import { focusManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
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

type TraceTree = components["schemas"]["TraceTree"];
type RunSkeleton = components["schemas"]["RunSkeleton"];

const TRACE = `/w/${WORKSPACE_ID}/traces/${TRACE_ID}`;
const STEP_A = "00000000-0000-4000-8000-0000000000e1";
const STEP_B = "00000000-0000-4000-8000-0000000000e2";

const tree = (runs: RunSkeleton[], fields: Partial<TraceTree> = {}): TraceTree => ({
  trace_id: TRACE_ID,
  ...ROOTED_TRACE,
  runs,
  run_count: runs.length,
  total_tokens: 3118,
  total_cost: 0.0021,
  start_time: "2026-11-07T11:58:00.000000Z",
  end_time: "2026-11-07T11:58:08.000000Z",
  ...fields,
});

const baseRoutes = (
  trace: NonNullable<FakeRoutes["GET /traces/{trace_id}"]>,
  extra: FakeRoutes = {},
) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /traces/{trace_id}": trace,
    ...extra,
  }) satisfies FakeRoutes;

const grid = () => screen.findByRole("treegrid", { name: "Steps" });
const rowOf = (name: string) =>
  screen.getAllByRole("row").find((row) => within(row).queryByRole("link", { name }) !== null);

const useTheClock = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

const typicalRuns = () => [
  skeleton({ id: STEP_A, name: "answer_ticket", depth: 0 }),
  skeleton({ name: "classify_intent", depth: 1 }),
  skeleton({ name: "lookup_refund_policy", depth: 1, status: "error" }),
  skeleton({ name: "draft_reply", depth: 1 }),
];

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

describe("the tree of a trace", () => {
  it("shows one row per step with name, bar and time, and the trace's header", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();
    expect(screen.getByRole("heading", { level: 1, name: "answer_ticket" })).toBeTruthy();
    expect(screen.getByText("1 step failed")).toBeTruthy();
    expect(screen.getByRole("link", { name: "All traces" })).toBeTruthy();
    expect(await screen.findByText("in support-agent")).toBeTruthy();
    expect(rowOf("classify_intent")).toBeTruthy();
    expect(screen.getAllByText("1.00 s").length).toBeGreaterThan(0);
    expect(screen.getByText("3,118")).toBeTruthy();
    expect(screen.getByText("$0.0021")).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "Step" })).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "Time" })).toBeTruthy();
  });

  it("names the failure as a word beside its accent", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();
    const failed = rowOf("lookup_refund_policy") as HTMLElement;
    expect(within(failed).getByText("error")).toBeTruthy();
  });

  it("selects the first failed step by default and shows it as selected", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();
    expect(rowOf("lookup_refund_policy")?.getAttribute("aria-selected")).toBe("true");
    expect(rowOf("classify_intent")?.getAttribute("aria-selected")).toBe("false");
  });

  it("selects the first real step when nothing failed", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: "only", depth: 0 })])),
    );
    await grid();
    expect(rowOf("only")?.getAttribute("aria-selected")).toBe("true");
    expect(screen.queryByText(/step failed/)).toBeNull();
  });

  it("opens the step named in the URL and updates the URL when one is clicked", async () => {
    const runs = [
      skeleton({ id: STEP_A, name: "first", depth: 0 }),
      skeleton({ id: STEP_B, name: "second", depth: 1 }),
    ];
    const { router } = renderApp(
      `${TRACE}?step=${STEP_B}`,
      baseRoutes(() => tree(runs)),
    );
    await grid();
    expect(rowOf("second")?.getAttribute("aria-selected")).toBe("true");

    fireEvent.click(screen.getByRole("link", { name: "first" }));

    await waitFor(() => expect(rowOf("first")?.getAttribute("aria-selected")).toBe("true"));
    expect(router.state.location.search).toMatchObject({ step: STEP_A });
  });

  it("selects the step when its bar or its time is clicked, as its name is", async () => {
    renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() =>
        tree([skeleton({ id: STEP_A, name: "first" }), skeleton({ id: STEP_B, name: "second" })]),
      ),
    );
    await grid();
    await waitFor(() => expect(rowOf("second")).toBeTruthy());
    const cell = (name: string, index: number) =>
      within(rowOf(name) as HTMLElement).getAllByRole("gridcell")[index] as HTMLElement;
    fireEvent.click(cell("second", 1));
    await waitFor(() => expect(rowOf("second")?.getAttribute("aria-selected")).toBe("true"));
    fireEvent.click(cell("first", 2));
    await waitFor(() => expect(rowOf("first")?.getAttribute("aria-selected")).toBe("true"));
  });

  it("lets a long trace or project name break, so it cannot widen the page", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: "a.very.long.dotted.identifier" })])),
    );
    await grid();
    const title = screen.getByRole("heading", { level: 1 });
    expect(title.className).toContain("wrap-anywhere");
    expect(title.className).toContain("min-w-0");
    const projectName = await screen.findByText(/^in /);
    expect(projectName.className).toContain("wrap-anywhere");
  });

  it("says a poll's new failure and a change of step in live regions", async () => {
    useTheClock();
    let failed = false;
    const runs = () => [
      skeleton({
        id: STEP_A,
        name: "agent",
        depth: 0,
        end_time: null,
        latency_ms: null,
        status: "pending",
      }),
      skeleton({ id: STEP_B, name: "tool", depth: 1, status: failed ? "error" : "success" }),
    ];
    renderApp(
      TRACE,
      baseRoutes(() => tree(runs(), { end_time: null }), {
        "GET /runs/{run_id}": (request) =>
          run({
            id: request.path.split("/").at(-1) as string,
            trace_id: TRACE_ID,
            name: request.path.endsWith(STEP_A) ? "agent" : "tool",
          }),
        "GET /feedback": () => ({ items: [], next_cursor: null }),
        "GET /feedback-configs": () => ({ items: [] }),
      }),
    );
    await grid();
    const header = screen.getByRole("banner", { name: "" });
    const attention = within(header)
      .getAllByRole("status")
      .find((element) => element.textContent === "") as HTMLElement;
    const stepNow = document.querySelector("aside output.sr-only") as HTMLElement;
    await waitFor(() => expect(stepNow.textContent).toBe("Showing agent"));

    failed = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });

    await screen.findByText("1 step failed");
    expect(attention.textContent).toBe("1 step failed");

    fireEvent.click(screen.getByRole("link", { name: "tool" }));
    await waitFor(() => expect(stepNow.textContent).toBe("Showing tool"));
  });

  it("keeps an unknown status from breaking a row", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: "odd", status: "paused" as never })])),
    );
    await grid();
    expect(within(rowOf("odd") as HTMLElement).getByText("paused")).toBeTruthy();
  });

  it("reads an unnamed step as unnamed", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: null })])),
    );
    await grid();
    expect(screen.getByRole("heading", { level: 1, name: "unnamed" })).toBeTruthy();
  });

  it("uses the run's project and drops its name when the project is gone", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns()), {
        "GET /projects/{project_id}": () => new ApiFailure(404, "not_found", "no such project"),
      }),
    );
    await grid();
    await waitFor(() =>
      expect(screen.getByRole("link", { name: "All traces" }).getAttribute("href")).toBe(
        `/w/${WORKSPACE_ID}`,
      ),
    );
    expect(screen.queryByText(/^in /)).toBeNull();
  });

  it("links back to the project's traces when the project is known", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();
    expect(screen.getByRole("link", { name: "All traces" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/traces`,
    );
  });
});

describe("loading and failures", () => {
  it("shows Loading while the tree is on its way", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => new Promise<TraceTree>(() => {})),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says a missing trace is not in this workspace, and offers to try again", async () => {
    let attempts = 0;
    renderApp(
      TRACE,
      baseRoutes(() => {
        attempts += 1;
        return attempts === 1
          ? new ApiFailure(404, "not_found", "no such trace")
          : tree(typicalRuns());
      }),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await grid();
    expect(screen.queryByText("Not found in this workspace")).toBeNull();
  });

  it("offers a retry for a server failure", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => new ApiFailure(500, "internal", "broken")),
    );
    expect(await screen.findByText("broken")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("keeps the rows and says they may be stale when a poll fails", async () => {
    useTheClock();
    let calls = 0;
    const runs = [
      skeleton({ name: "running-step", end_time: null, latency_ms: null, status: "pending" }),
    ];
    renderApp(
      TRACE,
      baseRoutes(() => {
        calls += 1;
        return calls === 1
          ? tree(runs, { end_time: null })
          : new ApiFailure(500, "internal", "broken");
      }),
    );
    await grid();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(await screen.findByText(/may be out of date/)).toBeTruthy();
    expect(rowOf("running-step")).toBeTruthy();
  });
});

describe("running spans", () => {
  const openRuns = () => [
    skeleton({ name: "agent", depth: 0, end_time: null, latency_ms: null, status: "pending" }),
    skeleton({ name: "tool", depth: 1, end_time: null, latency_ms: null, status: "pending" }),
  ];

  it("reads an open run as running with no time", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(openRuns(), { end_time: null })),
    );
    await grid();
    expect(within(rowOf("agent") as HTMLElement).getByText("running")).toBeTruthy();
  });

  it("polls every 3 s while a run is open, and stops when none is", async () => {
    useTheClock();
    let closed = false;
    const { api } = renderApp(
      TRACE,
      baseRoutes(() =>
        closed ? tree([skeleton({ name: "agent" })]) : tree(openRuns(), { end_time: null }),
      ),
    );
    await grid();
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(2);

    closed = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(3);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(3);
  });

  it("keeps the step it opened on when a poll finds an earlier failure", async () => {
    useTheClock();
    let failed = false;
    const runs = () => [
      skeleton({
        id: STEP_A,
        name: "agent",
        depth: 0,
        end_time: null,
        latency_ms: null,
        status: "pending",
      }),
      skeleton({ id: STEP_B, name: "tool", depth: 1, status: failed ? "error" : "success" }),
    ];
    renderApp(
      TRACE,
      baseRoutes(() => tree(runs(), { end_time: null }), {
        "GET /runs/{run_id}": (request) =>
          run({
            id: request.path.split("/").at(-1) as string,
            trace_id: TRACE_ID,
            name: request.path.endsWith(STEP_A) ? "agent" : "tool",
          }),
        "GET /feedback": () => ({ items: [], next_cursor: null }),
        "GET /feedback-configs": () => ({ items: [] }),
      }),
    );
    await grid();
    const aside = screen.getByRole("complementary", { name: "Step detail" });
    await within(aside).findByRole("heading", { level: 2, name: "agent" });
    fireEvent.click(await within(aside).findByRole("button", { name: "Add feedback" }));
    fireEvent.change(within(aside).getByLabelText(/^Key/), { target: { value: "half written" } });

    failed = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    await screen.findByText("1 step failed");

    expect(within(aside).getByRole("heading", { level: 2 }).textContent).toBe("agent");
    expect(within(aside).getByLabelText<HTMLInputElement>(/^Key/).value).toBe("half written");
    expect(rowOf("agent")?.getAttribute("aria-selected")).toBe("true");
  });

  it("polls every 15 s above 5,000 runs", async () => {
    useTheClock();
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => tree(openRuns(), { end_time: null, run_count: 5001 })),
    );
    await grid();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6500);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(2);
  });

  it("does not poll a finished trace", async () => {
    useTheClock();
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(1);
  });

  it("waits out Retry-After before polling again", async () => {
    useTheClock();
    let calls = 0;
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => {
        calls += 1;
        return calls === 1
          ? tree(openRuns(), { end_time: null })
          : new ApiFailure(503, "busy", "busy", { headers: { "retry-after": "20" } });
      }),
    );
    await grid();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    // The read and its three retries, each after 20 s.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(62_000);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(5);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    // Polling comes back only after the same wait, never at its 3 s.
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(5);
  });
});

describe("placeholders and broken instrumentation", () => {
  it("reads a parent that has not arrived as not received, with no bar or status", async () => {
    const runs = [
      skeleton({
        id: STEP_A,
        name: null,
        depth: 0,
        placeholder: true,
        status: "pending",
        end_time: null,
        latency_ms: null,
      }),
      skeleton({ name: "orphan", depth: 1 }),
    ];
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => tree(runs)),
    );
    await grid();
    const row = rowOf("not received") as HTMLElement;
    expect(within(row).queryByText("running")).toBeNull();
    expect(row.querySelector(".bg-bar, .bg-accent")).toBeNull();
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(1);
  });

  it("shows a failed step's status and its note together", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: "looped", status: "error", cycle: true })])),
    );
    await grid();
    const row = rowOf("looped") as HTMLElement;
    expect(within(row).getByText("error")).toBeTruthy();
    expect(within(row).getByText("Cycle: displayed edge repaired")).toBeTruthy();
  });

  it("shows a short note on a row whose edge was repaired", async () => {
    const runs = [
      skeleton({ name: "looped", cycle: true }),
      skeleton({ name: "twice", identity_conflict: true }),
    ];
    renderApp(
      TRACE,
      baseRoutes(() => tree(runs)),
    );
    await grid();
    expect(screen.getByText("Cycle: displayed edge repaired")).toBeTruthy();
    expect(screen.getByText("Identity conflict: displayed edge repaired")).toBeTruthy();
  });
});

describe("a large trace", () => {
  it("says the API stopped at the first 50,000 of N", async () => {
    const runs = Array.from({ length: 3 }, (_, i) => skeleton({ name: `s${i}`, status: "error" }));
    renderApp(
      TRACE,
      baseRoutes(() => tree(runs, { run_count: 61_200 })),
    );
    await grid();
    expect(await screen.findByText(/First 50,000 of 61,200 steps/)).toBeTruthy();
    expect(screen.getByText("at least 3 steps failed")).toBeTruthy();
  });

  it("counts only real runs against the stored total, not placeholders", async () => {
    const placeholder = skeleton({
      name: null,
      depth: 0,
      placeholder: true,
      status: "pending",
      end_time: null,
      latency_ms: null,
    });
    const real = Array.from({ length: 3 }, (_, i) => skeleton({ name: `s${i}`, status: "error" }));
    renderApp(
      TRACE,
      baseRoutes(() => tree([placeholder, ...real], { run_count: 4 })),
    );
    await grid();
    expect(await screen.findByText(/First 50,000 of 4 steps/)).toBeTruthy();
    expect(screen.getByText("at least 3 steps failed")).toBeTruthy();
  });

  it("reads a whole trace with placeholders as whole", async () => {
    const placeholder = skeleton({
      name: null,
      depth: 0,
      placeholder: true,
      status: "pending",
      end_time: null,
      latency_ms: null,
    });
    renderApp(
      TRACE,
      baseRoutes(() =>
        tree([placeholder, skeleton({ name: "s", status: "error" })], { run_count: 1 }),
      ),
    );
    await grid();
    expect(screen.getByText("1 step failed")).toBeTruthy();
    expect(screen.queryByText(/First 50,000/)).toBeNull();
  });

  it("renders only the rows in view for a trace of thousands of steps", async () => {
    const runs = Array.from({ length: 5000 }, (_, index) =>
      skeleton({ name: `step-${index}`, depth: index === 0 ? 0 : 1 }),
    );
    renderApp(
      TRACE,
      baseRoutes(() => tree(runs)),
    );
    const treegrid = await grid();
    const rows = treegrid.querySelectorAll("[data-step]");
    expect(rows.length).toBeGreaterThan(5);
    expect(rows.length).toBeLessThan(80);
  });
});

describe("the keyboard", () => {
  const nested = () => [
    skeleton({ id: STEP_A, name: "root", depth: 0 }),
    skeleton({ name: "child", depth: 1 }),
    skeleton({ name: "grandchild", depth: 2 }),
    skeleton({ id: STEP_B, name: "sibling", depth: 1 }),
  ];

  const focused = () => document.activeElement as HTMLElement;

  it("moves with Up and Down and Home and End, and keeps one row tabbable", async () => {
    renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() => tree(nested())),
    );
    const treegrid = await grid();
    const root = rowOf("root") as HTMLElement;
    root.focus();

    fireEvent.keyDown(focused(), { key: "ArrowDown" });
    expect(focused()).toBe(rowOf("child"));
    fireEvent.keyDown(focused(), { key: "ArrowDown" });
    expect(focused()).toBe(rowOf("grandchild"));
    fireEvent.keyDown(focused(), { key: "ArrowUp" });
    expect(focused()).toBe(rowOf("child"));
    fireEvent.keyDown(focused(), { key: "End" });
    expect(focused()).toBe(rowOf("sibling"));
    fireEvent.keyDown(focused(), { key: "Home" });
    expect(focused()).toBe(rowOf("root"));
    expect(treegrid.querySelectorAll('[tabindex="0"]')).toHaveLength(1);
  });

  it("collapses and expands with Left and Right, and moves to the parent", async () => {
    renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() => tree(nested())),
    );
    await grid();
    const child = rowOf("child") as HTMLElement;
    child.focus();

    fireEvent.keyDown(focused(), { key: "ArrowLeft" });
    await waitFor(() => expect(rowOf("grandchild")).toBeUndefined());
    expect(child.getAttribute("aria-expanded")).toBe("false");

    fireEvent.keyDown(focused(), { key: "ArrowRight" });
    await waitFor(() => expect(rowOf("grandchild")).toBeDefined());

    fireEvent.keyDown(focused(), { key: "ArrowRight" });
    expect(focused()).toBe(rowOf("grandchild"));
    fireEvent.keyDown(focused(), { key: "ArrowLeft" });
    expect(focused()).toBe(rowOf("child"));
  });

  it("selects with Enter, and the URL follows", async () => {
    const { router } = renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() => tree(nested())),
    );
    await grid();
    (rowOf("sibling") as HTMLElement).focus();

    fireEvent.keyDown(focused(), { key: "Enter" });

    await waitFor(() => expect(rowOf("sibling")?.getAttribute("aria-selected")).toBe("true"));
    expect(router.state.location.search).toMatchObject({ step: STEP_B });
  });

  it("keeps the scroller itself on the focus path, for the columns beside the view", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(nested())),
    );
    const treegrid = await grid();
    expect((treegrid.parentElement as HTMLElement).getAttribute("tabindex")).toBe("0");
    expect(screen.getByRole("group", { name: "Steps, scrollable" })).toBe(treegrid.parentElement);
  });

  it("collapses with the row's own control, and keeps it to itself", async () => {
    renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() => tree(nested())),
    );
    await grid();
    fireEvent.click(screen.getByRole("button", { name: "Collapse root" }));
    await waitFor(() => expect(rowOf("child")).toBeUndefined());
    expect(rowOf("root")?.getAttribute("aria-selected")).toBe("true");
  });

  it("leaves the browser its own shortcuts", async () => {
    renderApp(
      `${TRACE}?step=${STEP_A}`,
      baseRoutes(() => tree(nested())),
    );
    await grid();
    const root = rowOf("root") as HTMLElement;
    root.focus();
    fireEvent.keyDown(focused(), { key: "ArrowDown", altKey: true });
    expect(focused()).toBe(root);
  });

  it("makes a row in view tabbable even when the selected one is off screen", async () => {
    const runs = Array.from({ length: 2000 }, (_, index) =>
      skeleton({
        ...(index === 1999 ? { id: STEP_B } : {}),
        name: `s-${index}`,
        depth: index === 0 ? 0 : 1,
      }),
    );
    renderApp(
      `${TRACE}?step=${STEP_B}`,
      baseRoutes(() => tree(runs)),
    );
    const treegrid = await grid();
    expect(treegrid.querySelectorAll('[tabindex="0"]')).toHaveLength(1);
  });
});

describe("keeping a row in view", () => {
  // 8 px of padding and the 34 px of column heads come before the first row, so the
  // row at a position p ends at 42 + (p + 1) * 44.
  const VIEW_HEIGHT = 860;
  const longTrace = (selectedIndex = -1) =>
    Array.from({ length: 400 }, (_, index) =>
      skeleton({
        ...(index === selectedIndex ? { id: STEP_B } : {}),
        name: `s-${index}`,
        depth: index === 0 ? 0 : 1,
      }),
    );
  let scrollTo: ReturnType<typeof vi.spyOn>;
  /** Of the tree: the flow above it scrolls too, to show the step being read. */
  const lastScrollTop = () => {
    const last = scrollTo.mock.contexts.findLastIndex(
      (element: unknown) => (element as Element).getAttribute("aria-label") === "Steps, scrollable",
    );
    return (scrollTo.mock.calls[last]?.[0] as ScrollToOptions | undefined)?.top;
  };

  beforeEach(() => {
    scrollTo = vi.spyOn(Element.prototype, "scrollTo");
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get: () => 400 * 44 + 66,
    });
  });

  afterEach(() => {
    Reflect.deleteProperty(HTMLElement.prototype, "scrollHeight");
    scrollTo.mockRestore();
  });

  it("opens a step of the URL with the whole of its row above the fold", async () => {
    renderApp(
      `${TRACE}?step=${STEP_B}`,
      baseRoutes(() => tree(longTrace(100))),
    );
    await grid();
    await waitFor(() => expect(lastScrollTop()).toBe(42 + 101 * 44 - VIEW_HEIGHT));
  });

  it("moves by a screenful with PageDown and PageUp, and keeps the focus on a row", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(longTrace())),
    );
    await grid();
    (rowOf("s-0") as HTMLElement).focus();

    // 860 px of view, less 42 px above the rows, holds 18 rows of 44 px.
    fireEvent.keyDown(document.activeElement as HTMLElement, { key: "PageDown" });
    await waitFor(() => expect(document.activeElement).toBe(rowOf("s-18")));

    fireEvent.keyDown(document.activeElement as HTMLElement, { key: "PageUp" });
    await waitFor(() => expect(document.activeElement).toBe(rowOf("s-0")));
  });

  it("keeps the focused row in the page when the view scrolls far from it", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(longTrace())),
    );
    const treegrid = await grid();
    const scroller = treegrid.parentElement as HTMLElement;
    const row = rowOf("s-0") as HTMLElement;
    row.focus();

    scroller.scrollTop = 9000;
    fireEvent.scroll(scroller);

    await waitFor(() => expect(rowOf("s-200")).toBeDefined());
    expect(row.isConnected).toBe(true);
    expect(document.activeElement).toBe(row);

    // Once the focus has gone elsewhere the row is ordinary again.
    row.blur();
    fireEvent.scroll(scroller);
    await waitFor(() => expect(row.isConnected).toBe(false));
  });

  it("brings the next row wholly into view at the bottom edge", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(longTrace())),
    );
    await grid();
    (rowOf("s-18") as HTMLElement).focus();

    fireEvent.keyDown(document.activeElement as HTMLElement, { key: "ArrowDown" });

    expect(lastScrollTop()).toBe(42 + 20 * 44 - VIEW_HEIGHT);
  });

  it("keeps a row from going up under the column heads", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(longTrace())),
    );
    const treegrid = await grid();
    const scroller = treegrid.parentElement as HTMLElement;
    scroller.scrollTop = 1000;
    fireEvent.scroll(scroller);
    await waitFor(() => expect(rowOf("s-23")).toBeDefined());
    (rowOf("s-23") as HTMLElement).focus();

    fireEvent.keyDown(document.activeElement as HTMLElement, { key: "ArrowUp" });

    // The row starts at 42 + 22 * 44 = 1010: its top comes to rest just under the heads.
    expect(lastScrollTop()).toBe(1010 - 42);
  });
});

describe("a trace without a root", () => {
  const placeholder = skeleton({ id: "p", placeholder: true, depth: 0, name: null });
  const head = skeleton({ id: STEP_A, name: "first child", depth: 1 });

  it("keeps reading while its root is awaited, and stops once it is not", async () => {
    useTheClock();
    let rootState: TraceTree["root_state"] = "awaiting";
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => tree([placeholder, head], { head_run_id: STEP_A, root_state: rootState })),
    );
    await grid();
    expect(screen.getByText("root not received yet")).toBeDefined();
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(2);

    rootState = "absent";
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3100);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(3);
    expect(screen.getByText("no root received")).toBeDefined();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(9000);
    });
    expect(api.requestsTo("GET /traces/{trace_id}")).toHaveLength(3);
  });

  it("takes its title from head_run_id, not from the shallowest run", async () => {
    renderApp(
      TRACE,
      baseRoutes(() =>
        tree([placeholder, head, skeleton({ name: "later", depth: 1 })], {
          head_run_id: STEP_A,
          root_state: "awaiting",
        }),
      ),
    );

    expect(await screen.findByRole("heading", { name: "first child" })).toBeDefined();
  });

  it("says the root has not been received, in muted", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([placeholder, head], { head_run_id: STEP_A, root_state: "awaiting" })),
    );
    await grid();

    const note = screen.getByText("root not received yet");
    expect(note.parentElement?.className.split(" ")).toContain("text-muted");
    expect(note.parentElement?.className.split(" ")).not.toContain("text-accent");
    expect(screen.getByText(/its status, latency, input and output are unknown/)).toBeDefined();
  });

  it("says a root that has not come for an hour is absent, never a failure", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([placeholder, head], { head_run_id: STEP_A, root_state: "absent" })),
    );
    await grid();

    const note = screen.getByText("no root received");
    expect(note.parentElement?.className.split(" ")).not.toContain("text-accent");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText(/failed/i)).toBeNull();
  });

  it("says when its parent is in another process", async () => {
    renderApp(
      TRACE,
      baseRoutes(() =>
        tree([head], { head_run_id: STEP_A, root_state: "awaiting", remote_parent: true }),
      ),
    );
    await grid();

    expect(screen.getByText(/Its parent is in another process/)).toBeDefined();
  });

  it("says nothing of the root once one arrived", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree(typicalRuns())),
    );
    await grid();

    expect(screen.queryByText("root not received yet")).toBeNull();
    expect(screen.queryByText("no root received")).toBeNull();
    expect(screen.queryByText(/another process/)).toBeNull();
  });

  it("does not say another process for a local parent still awaited", async () => {
    renderApp(
      TRACE,
      baseRoutes(() => tree([placeholder, head], { head_run_id: STEP_A, root_state: "awaiting" })),
    );
    await grid();

    expect(screen.queryByText(/another process/)).toBeNull();
  });
});

describe("the project of a trace", () => {
  it("reads the head's project, which may be another project than the last used", async () => {
    const { api } = renderApp(
      TRACE,
      baseRoutes(() => tree([skeleton({ name: "other", project_id: OTHER_PROJECT_ID })])),
    );
    await grid();
    await waitFor(() =>
      expect(api.requestsTo("GET /projects/{project_id}").at(-1)?.path).toContain(OTHER_PROJECT_ID),
    );
  });
});
