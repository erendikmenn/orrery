import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
  OTHER_WORKSPACE_ID,
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type ProjectStats = components["schemas"]["ProjectStats"];
type StatsBucket = components["schemas"]["StatsBucket"];

const STATS = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/stats`;

function bucket(start: string, fields: Partial<StatsBucket> = {}): StatsBucket {
  return {
    start,
    run_count: 0,
    error_count: 0,
    rootless_trace_count: 0,
    rootless_error_trace_count: 0,
    prompt_tokens: 0,
    ...fields,
  };
}

const START = "2026-11-08T10:00:00Z";
const NEXT = "2026-11-08T11:00:00Z";
const LATER = "2026-11-08T12:00:00Z";

function answer(fields: Partial<ProjectStats> = {}): ProjectStats {
  return {
    project_id: PROJECT_ID,
    from: "2026-11-07T12:00:00Z",
    to: "2026-11-08T12:00:00Z",
    interval: "1h",
    totals: bucket(START, {
      run_count: 1204,
      error_count: 12,
      error_rate: 0.01,
      latency_p50_ms: 1200,
      latency_p99_ms: 8400,
      total_tokens: 3118,
      total_cost: 0.0021,
    }),
    buckets: [
      bucket(START, {
        run_count: 2,
        error_count: 1,
        error_rate: 0.5,
        latency_p50_ms: 1000,
        latency_p99_ms: 4000,
        first_token_p50_ms: 200,
        total_tokens: 40,
        total_cost: 0.001,
      }),
      bucket(NEXT, { run_count: 3, total_tokens: 12 }),
    ],
    feedback_stats: {
      helpful: { n: 7, avg: 0.85, values: { yes: 5, no: 2 }, errors: 1, comments: 2 },
    },
    project_feedback_stats: { quality: { n: 1, avg: 1 } },
    ...fields,
  };
}

type StatsRoute = NonNullable<FakeRoutes["GET /projects/{project_id}/stats"]>;

const routes = (stats: StatsRoute, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}/stats": stats,
    ...extra,
  }) satisfies FakeRoutes;

const requests = (api: ReturnType<typeof renderApp>["api"]) =>
  api.requestsTo("GET /projects/{project_id}/stats");

const heading = () => screen.findByRole("heading", { name: "Stats", level: 1 });
const slider = () => screen.findByRole("slider", { name: "Read one interval" });
const totals = async () => (await screen.findByText("Runs")).closest("dl") as HTMLElement;
const totalsText = async () => (await totals()).textContent;

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("reading the stats", () => {
  it("asks for this project over the last 24 hours, at the default interval, root runs only", async () => {
    const before = Date.now();
    const { api } = renderApp(
      STATS,
      routes(() => answer()),
    );
    await totals();
    const request = requests(api)[0];
    expect(request?.headers.get("x-workspace-id")).toBe(WORKSPACE_ID);
    expect(request?.query.get("interval")).toBe("15m");
    expect(request?.query.get("root_only")).toBe("true");
    const from = Date.parse(request?.query.get("from") ?? "");
    const to = Date.parse(request?.query.get("to") ?? "");
    expect(to).toBeGreaterThanOrEqual(before);
    expect(to - from).toBe(86_400_000);
  });

  it("reads the interval and root_only from the URL", async () => {
    const { api } = renderApp(
      `${STATS}?range=7d&interval=6h&root_only=false`,
      routes(() => answer()),
    );
    await totals();
    const request = requests(api)[0];
    expect(request?.query.get("interval")).toBe("6h");
    expect(request?.query.get("root_only")).toBe("false");
    expect((screen.getByLabelText("Range") as HTMLSelectElement).value).toBe("7d");
  });

  it("shows the totals in words, accent only on what failed", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const text = await totalsText();
    expect(text).toContain("Runs1,204");
    expect(text).toContain("Errors12");
    expect(text).toContain("Error rate1.0%");
    expect(text).toContain("p501.20 s");
    expect(text).toContain("p998.40 s");
    expect(text).toContain("Tokens3,118");
    expect(text).toContain("Cost$0.0021");
    expect(screen.getByText("12").className).toContain("text-accent");
    expect(screen.getByText("1,204").className).not.toContain("text-accent");
  });

  it("shows no accent in the totals or the error rate when nothing failed", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 2, error_count: 0, error_rate: 0 }),
          buckets: [bucket(START, { run_count: 2, error_rate: 0 })],
          feedback_stats: {},
          project_feedback_stats: {},
        }),
      ),
    );
    await totals();
    expect(document.querySelector(".text-accent, .stroke-accent, .fill-accent")).toBeNull();
  });

  it("draws each chart, and only errors use accent", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    await totals();
    for (const title of [
      "Runs and errors",
      "Error rate",
      "Latency",
      "First token p50",
      "Tokens",
      "Cost",
    ]) {
      expect(screen.getByText(title, { selector: "figcaption span" })).toBeTruthy();
    }
    expect(document.querySelectorAll("figure")).toHaveLength(6);
    expect(document.querySelectorAll(".stroke-accent, .fill-accent")).toHaveLength(2);
    // Each chart says the top of its scale in words.
    expect(screen.getByText("max 3")).toBeTruthy();
    expect(screen.getByText("max 4.00 s")).toBeTruthy();
    expect(screen.getByText("max $0.0010")).toBeTruthy();
  });

  it("offers only the intervals the range allows", async () => {
    renderApp(
      `${STATS}?range=30d`,
      routes(() => answer()),
    );
    await totals();
    const select = screen.getByLabelText("Interval") as HTMLSelectElement;
    expect([...select.options].map((option) => option.value)).toEqual(["1h", "6h", "1d"]);
    expect(select.value).toBe("6h");
  });

  it("keeps a picked interval in the URL, and drops one the range would use anyway", async () => {
    const { api, router } = renderApp(
      STATS,
      routes(() => answer()),
    );
    await totals();
    const select = screen.getByLabelText("Interval");
    fireEvent.change(select, { target: { value: "1h" } });
    await waitFor(() => expect(requests(api).at(-1)?.query.get("interval")).toBe("1h"));
    expect(router.state.location.search).toMatchObject({ interval: "1h" });
    // Back to the default, which is already read: nothing fresher to ask for.
    fireEvent.change(select, { target: { value: "15m" } });
    await waitFor(() => expect(router.state.location.search).not.toHaveProperty("interval"));
    expect((screen.getByLabelText("Interval") as HTMLSelectElement).value).toBe("15m");
  });

  it("toggles root runs only, pressed by default", async () => {
    const { api, router } = renderApp(
      STATS,
      routes(() => answer()),
    );
    await totals();
    const toggle = screen.getByRole("button", { name: "Root runs only" });
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(toggle);
    await waitFor(() => expect(requests(api).at(-1)?.query.get("root_only")).toBe("false"));
    expect(router.state.location.search).toMatchObject({ root_only: false });
  });

  it.each([1, 2, 3])("draws the time axis of %i buckets with one mark per place", async (count) => {
    const noise = vi.spyOn(console, "error");
    renderApp(
      STATS,
      routes(() =>
        answer({
          buckets: Array.from({ length: count }, (_, index) =>
            bucket(new Date(Date.UTC(2026, 10, 8, index)).toISOString(), { run_count: 1 }),
          ),
        }),
      ),
    );
    await totals();
    expect(noise.mock.calls.filter(([message]) => String(message).includes("same key"))).toEqual(
      [],
    );
    // The end stays when the width has room only for the marks that matter.
    const axis = document.querySelector(".font-mono.h-4") as HTMLElement;
    expect(axis.lastElementChild?.className).not.toContain("hidden");
  });

  it("moves through the buckets by keyboard, and speaks each one", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const input = await slider();
    expect(input.getAttribute("aria-valuetext")).toBe("No interval selected");
    fireEvent.keyDown(input, { key: "Home" });
    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain("runs 2, errors 1, error rate 50.0%"),
    );
    fireEvent.keyDown(input, { key: "ArrowRight" });
    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain("runs 3, errors 0, error rate -"),
    );
    fireEvent.keyDown(input, { key: "PageDown" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toContain("runs 2"));
    fireEvent.keyDown(input, { key: "End" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toContain("runs 3"));
  });

  it("forgets the reader's place when a shorter list of buckets arrives", async () => {
    let reply = answer({
      buckets: [
        bucket(START, { run_count: 1 }),
        bucket(NEXT, { run_count: 2 }),
        bucket(LATER, { run_count: 3 }),
      ],
    });
    renderApp(
      STATS,
      routes(() => reply),
    );
    const input = await slider();
    fireEvent.keyDown(input, { key: "End" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toContain("runs 3"));
    expect(document.querySelector(".pointer-events-none.w-px")).not.toBeNull();
    reply = answer({ buckets: [bucket(START, { run_count: 1 })] });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toBe("No interval selected"));
    expect(document.querySelector(".pointer-events-none.w-px")).toBeNull();
  });

  it("reads a bucket with ArrowUp and ArrowDown too, from the first press", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const input = await slider();
    expect(input.getAttribute("aria-valuetext")).toBe("No interval selected");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toContain("runs 3"));
    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toContain("runs 2"));
  });

  it("shows the bucket a keyboard reads, with its figures named", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const input = await slider();
    fireEvent.keyDown(input, { key: "Home" });
    await waitFor(() => expect(screen.getByText("first token")).toBeTruthy());
    const main = document.querySelector("main") as HTMLElement;
    expect(main.textContent).toContain("0.20 s");
  });

  const fourBuckets = () =>
    answer({
      buckets: [10, 20, 30, 40].map((run_count, index) =>
        bucket(new Date(Date.UTC(2026, 10, 8, 10 + index)).toISOString(), { run_count }),
      ),
    });

  /** Puts the chart at 100 to 500 px, since happy-dom lays nothing out. */
  const chartAt100Wide400 = () =>
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      left: 100,
      top: 0,
      right: 500,
      bottom: 400,
      width: 400,
      height: 400,
      x: 100,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect);

  it("reads the bucket under the pointer as it moves, and lets go when a mouse leaves", async () => {
    renderApp(
      STATS,
      routes(() => fourBuckets()),
    );
    const input = await slider();
    chartAt100Wide400();
    // 60% of the width of four buckets is the third one.
    fireEvent.pointerMove(input, { clientX: 340, pointerType: "mouse" });
    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain("runs 30, errors 0"),
    );
    fireEvent.pointerLeave(input, { pointerType: "touch" });
    expect(input.getAttribute("aria-valuetext")).toContain("runs 30, errors 0");
    fireEvent.pointerLeave(input, { pointerType: "mouse" });
    await waitFor(() => expect(input.getAttribute("aria-valuetext")).toBe("No interval selected"));
  });

  it("reads the bucket under a press, not the one the native slider rounds to", async () => {
    renderApp(
      STATS,
      routes(() => fourBuckets()),
    );
    const input = await slider();
    chartAt100Wide400();
    // 20% of four buckets is the first; the browser's own slider then says the second.
    fireEvent.pointerDown(input, { clientX: 180, pointerId: 1 });
    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain("runs 10, errors 0"),
    );
    fireEvent.change(input, { target: { value: "1" } });
    expect(input.getAttribute("aria-valuetext")).toContain("runs 10, errors 0");
    fireEvent.pointerUp(input, { clientX: 180, pointerId: 1 });
    // A change with no press is a screen reader's, and counts.
    fireEvent.change(input, { target: { value: "2" } });
    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain("runs 30, errors 0"),
    );
  });

  it("does not poll", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      STATS,
      routes(() => answer()),
    );
    await waitFor(() => expect(requests(api).length).toBe(1));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(requests(api)).toHaveLength(1);
  });

  it("moves a preset's end to now on every read", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      STATS,
      routes(() => answer()),
    );
    await totals();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(requests(api)).toHaveLength(2));
    const firstTo = Date.parse(requests(api)[0]?.query.get("to") ?? "");
    const secondTo = Date.parse(requests(api)[1]?.query.get("to") ?? "");
    expect(secondTo - firstTo).toBeGreaterThanOrEqual(60_000);
  });

  it("states the top of an all-zero chart as 0, not 1", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 2, error_count: 0, error_rate: 0 }),
          buckets: [bucket(START, { run_count: 2, error_rate: 0, total_tokens: 0 })],
          feedback_stats: {},
          project_feedback_stats: {},
        }),
      ),
    );
    await totals();
    expect(screen.getAllByText("max 0").length).toBeGreaterThan(0);
    expect(screen.queryByText("max 1")).toBeNull();
  });

  it("re-reads on Refresh, keeping what it shows until the answer", async () => {
    let reply = answer();
    const { api } = renderApp(
      STATS,
      routes(() => reply),
    );
    await totals();
    reply = answer({
      totals: bucket(START, { run_count: 5, error_count: 0, error_rate: 0 }),
    });
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(async () => expect(await totalsText()).toContain("Runs5"));
    expect(requests(api)).toHaveLength(2);
  });
});

describe("the feedback tables", () => {
  it("shows runs' and the project's feedback, most entries first", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const runs = await screen.findByRole("table", { name: "Feedback on runs in this range" });
    expect(runs.textContent).toContain("helpful");
    expect(runs.textContent).toContain("0.85");
    expect(runs.textContent).toContain("yes 5, no 2");
    expect(
      await screen.findByRole("table", {
        name: "Feedback on the project, over its whole history",
      }),
    ).toBeTruthy();
    // A key with feedback errors is the only feedback fact that can be accent.
    const errors = within(runs).getByText("1", { selector: "span.font-mono" });
    expect(errors.closest(".text-accent")).not.toBeNull();
  });

  it("gives a scrolling table a keyboard stop, for its rows have no links", async () => {
    renderApp(
      STATS,
      routes(() => answer()),
    );
    const region = await screen.findByRole("group", {
      name: "Feedback on runs in this range, scrollable",
    });
    expect(region.getAttribute("tabindex")).toBe("0");
  });

  it("names a long key in full, since its cell cuts it short", async () => {
    const longKey = `verdict-of-the-long-running-reviewer-${"x".repeat(40)}`;
    renderApp(
      STATS,
      routes(() => answer({ feedback_stats: { [longKey]: { n: 1 } } })),
    );
    const table = await screen.findByRole("table", { name: "Feedback on runs in this range" });
    expect(within(table).getByTitle(longKey).textContent).toBe(longKey);
  });

  it("orders keys and value labels by entries, then by name", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          feedback_stats: {
            alpha: { n: 1 },
            beta: { n: 9, values: { no: 1, yes: 5, maybe: 1 } },
            gamma: { n: 9 },
          },
        }),
      ),
    );
    const table = await screen.findByRole("table", { name: "Feedback on runs in this range" });
    const keys = within(table)
      .getAllByRole("row")
      .slice(1)
      .map((row) => within(row).getAllByRole("cell")[0]?.textContent);
    expect(keys).toEqual(["beta", "gamma", "alpha"]);
    expect(table.textContent).toContain("yes 5, maybe 1, no 1");
  });

  it("says when the value labels of a key are capped, at 20 and not before", async () => {
    const labels = (count: number) =>
      Object.fromEntries(Array.from({ length: count }, (_, index) => [`label-${index}`, 1]));
    let count = 19;
    const { queryClient } = renderApp(
      STATS,
      routes(() => answer({ feedback_stats: { key: { n: 5, values: labels(count) } } })),
    );
    await screen.findByRole("table", { name: "Feedback on runs in this range" });
    expect(screen.queryByText(/At most 100 keys/)).toBeNull();
    count = 20;
    await act(async () => {
      await queryClient.refetchQueries();
    });
    expect(await screen.findByText(/At most 100 keys/)).toBeTruthy();
  });

  it("says when the feedback is capped", async () => {
    const stats: components["schemas"]["FeedbackStats"] = {};
    for (let index = 0; index < 100; index += 1) {
      stats[`key-${index}`] = { n: 1 };
    }
    renderApp(
      STATS,
      routes(() => answer({ feedback_stats: stats })),
    );
    expect(await screen.findByText(/At most 100 keys/)).toBeTruthy();
  });

  it("says when there is no feedback", async () => {
    renderApp(
      STATS,
      routes(() => answer({ feedback_stats: {}, project_feedback_stats: {} })),
    );
    expect(await screen.findByText("No feedback in this range.")).toBeTruthy();
  });

  it("shows a value label as text, never as markup", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          feedback_stats: { label: { n: 1, values: { "<b>bold</b>": 1 } } },
        }),
      ),
    );
    const table = await screen.findByRole("table", { name: "Feedback on runs in this range" });
    expect(table.textContent).toContain("<b>bold</b> 1");
    expect(table.querySelector("b")).toBeNull();
  });
});

describe("rootless traces", () => {
  const withRootless = (fields: Partial<StatsBucket>) =>
    routes(() =>
      answer({
        totals: bucket(START, fields),
        buckets: [bucket(START, fields)],
      }),
    );

  it("names them beside the run counts, never added in", async () => {
    renderApp(
      STATS,
      withRootless({
        run_count: 5,
        error_count: 1,
        error_rate: 0.2,
        rootless_trace_count: 2,
        rootless_error_trace_count: 1,
      }),
    );

    const facts = await screen.findByText("Runs");
    const list = facts.closest("dl") as HTMLElement;
    expect(within(list).getByText("Runs").parentElement?.textContent).toBe("Runs5");
    expect(within(list).getByText("Rootless traces").parentElement?.textContent).toBe(
      "Rootless traces2",
    );
    expect(within(list).getByText("Rootless with errors").parentElement?.textContent).toBe(
      "Rootless with errors1",
    );
    const errorCount = within(list).getByText("Rootless with errors").nextElementSibling;
    expect((errorCount as HTMLElement).className.split(" ")).toContain("text-accent");
  });

  it("uses no accent for rootless errors when there are none", async () => {
    renderApp(STATS, withRootless({ run_count: 5, rootless_trace_count: 2 }));

    const label = await screen.findByText("Rootless with errors");
    expect((label.nextElementSibling as HTMLElement).className.split(" ")).not.toContain(
      "text-accent",
    );
  });

  it("does not call a range of only rootless traces empty", async () => {
    renderApp(STATS, withRootless({ run_count: 0, rootless_trace_count: 3 }));

    expect(await screen.findByText("Rootless traces")).toBeTruthy();
    expect(screen.queryByText("No runs in this range")).toBeNull();
  });

  it("names the rootless counts for one interval in the reader", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 1, rootless_trace_count: 1 }),
          buckets: [
            bucket(START, { run_count: 1, rootless_trace_count: 1, rootless_error_trace_count: 1 }),
          ],
        }),
      ),
    );

    const input = await slider();
    fireEvent.keyDown(input, { key: "Home" });

    await waitFor(() =>
      expect(input.getAttribute("aria-valuetext")).toContain(
        "rootless traces 1, rootless with errors 1",
      ),
    );
  });

  it("says traces without a root are counted apart under Root runs only", async () => {
    renderApp(STATS, withRootless({ run_count: 5, rootless_trace_count: 2 }));

    expect(await screen.findByText(/Traces without a root are counted apart/)).toBeTruthy();
  });

  it("does not say so when counting every run", async () => {
    renderApp(`${STATS}?root_only=false`, withRootless({ run_count: 5, rootless_trace_count: 2 }));

    await screen.findByText("Rootless traces");
    expect(screen.queryByText(/Traces without a root are counted apart/)).toBeNull();
  });
});

describe("empty", () => {
  it("says there are no runs in this range, with the next step", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START),
          buckets: [bucket(START)],
          feedback_stats: {},
          project_feedback_stats: {},
        }),
      ),
    );
    expect(await screen.findByText("No runs in this range")).toBeTruthy();
    expect(screen.getByText(/try a wider range/)).toBeTruthy();
    expect(screen.queryByRole("slider")).toBeNull();
    expect(document.querySelectorAll("figure")).toHaveLength(0);
  });

  it("still shows the project's feedback, which is not bound to the range", async () => {
    renderApp(
      STATS,
      routes(() => answer({ totals: bucket(START), buckets: [bucket(START)], feedback_stats: {} })),
    );
    await screen.findByText("No runs in this range");
    expect(
      screen.getByRole("table", { name: "Feedback on the project, over its whole history" }),
    ).toBeTruthy();
  });

  it("makes no read and says so for a range no interval fits", async () => {
    const from = "2010-01-01T00:00:00.000Z";
    const to = "2020-01-01T00:00:00.000Z";
    const { api } = renderApp(
      `${STATS}?range=custom&from=${from}&to=${to}`,
      routes(() => answer()),
    );
    expect(await screen.findByText("This range is too long to chart")).toBeTruthy();
    expect(requests(api)).toHaveLength(0);
    expect(screen.queryByLabelText("Interval")).toBeNull();
    // A read that would be refused has no business being one press away.
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });
});

describe("loading", () => {
  it("keeps the frame, then adds Still working after 5 s", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderApp(
      STATS,
      routes(() => new Promise<ProjectStats>(() => {})),
    );
    await heading();
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.getByLabelText("Range")).toBeTruthy();
    expect(screen.queryByText("Still working")).toBeNull();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5100);
    });
    expect(screen.getByText("Still working")).toBeTruthy();
  });

  it("keeps the numbers while a refresh reads, and says it is working", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let hold: () => void = () => {};
    let calls = 0;
    renderApp(
      STATS,
      routes(() => {
        calls += 1;
        return calls === 1
          ? answer()
          : new Promise<ProjectStats>((resolve) => {
              hold = () => resolve(answer());
            });
      }),
    );
    await totals();
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await screen.findByText("Reading ...");
    expect(await totalsText()).toContain("Runs1,204");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5100);
    });
    expect(screen.getByText("Still working")).toBeTruthy();
    hold();
    await waitFor(() => expect(screen.queryByText("Still working")).toBeNull());
  });

  it("waits for the answer before an empty state of the next range", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let calls = 0;
    const { router } = renderApp(
      STATS,
      routes(() => {
        calls += 1;
        return calls === 1
          ? answer({
              totals: bucket(START),
              buckets: [bucket(START)],
              feedback_stats: {},
              project_feedback_stats: {},
            })
          : new Promise<ProjectStats>(() => {});
      }),
    );
    await screen.findByText("No runs in this range");
    await act(async () => {
      await router.navigate({
        to: "/w/$workspaceId/p/$projectId/stats",
        params: { workspaceId: WORKSPACE_ID, projectId: PROJECT_ID },
        search: { range: "7d" },
      });
    });
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByText("No runs in this range")).toBeNull();
  });
});

describe("while another read is on the way", () => {
  const navigateTo = async (
    router: ReturnType<typeof renderApp>["router"],
    params: { workspaceId: string; projectId: string },
    search = {},
  ) => {
    await act(async () => {
      await router.navigate({ to: "/w/$workspaceId/p/$projectId/stats", params, search });
    });
  };

  const onceThenWaits = () => {
    let calls = 0;
    return () => {
      calls += 1;
      return calls === 1 ? answer() : new Promise<ProjectStats>(() => {});
    };
  };

  it("keeps the numbers while a changed filter reads, with no flicker", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { router } = renderApp(STATS, routes(onceThenWaits()));
    await totals();
    await navigateTo(router, { workspaceId: WORKSPACE_ID, projectId: PROJECT_ID }, { range: "7d" });
    expect(await screen.findByText("Reading ...")).toBeTruthy();
    expect(await totalsText()).toContain("Runs1,204");
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it.each([
    ["project", WORKSPACE_ID, OTHER_PROJECT_ID],
    ["workspace", OTHER_WORKSPACE_ID, PROJECT_ID],
  ])("shows no numbers of another %s", async (_, workspaceId, projectId) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { router } = renderApp(
      STATS,
      routes(onceThenWaits(), {
        "GET /workspaces": () => ({
          items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
        }),
        "GET /projects": () => ({
          items: [project(), project(OTHER_PROJECT_ID, "other")],
          next_cursor: null,
        }),
      }),
    );
    await totals();
    expect(screen.getByText("1,204")).toBeTruthy();
    await navigateTo(router, { workspaceId, projectId });
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByText("1,204")).toBeNull();
  });
});

describe("error", () => {
  it("shows why, with its request id", async () => {
    renderApp(
      STATS,
      routes(() => new ApiFailure(500, "internal", "The store failed.")),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("The store failed.");
    expect(alert.textContent).toContain("req-test");
  });

  it("suggests a shorter range after a 503 with Retry-After has used up its retries", async () => {
    const { api } = renderApp(
      STATS,
      routes(
        () =>
          new ApiFailure(503, "busy", "The read did not finish.", {
            headers: { "retry-after": "0" },
          }),
      ),
    );
    expect(await screen.findByText(/passed its deadline/, {}, { timeout: 4000 })).toBeTruthy();
    expect(requests(api)).toHaveLength(4);
  });

  it("suggests a shorter range too when a refresh fails that way, keeping the numbers", async () => {
    let calls = 0;
    renderApp(
      STATS,
      routes(() => {
        calls += 1;
        return calls === 1
          ? answer()
          : new ApiFailure(503, "busy", "The read did not finish.", {
              headers: { "retry-after": "0" },
            });
      }),
    );
    await totals();
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(
      await screen.findByText(/A shorter range reads less and may finish/, {}, { timeout: 4000 }),
    ).toBeTruthy();
    expect(await totalsText()).toContain("Runs1,204");
  });

  it("does not suggest a shorter range for a 503 that needs an operator", async () => {
    renderApp(
      STATS,
      routes(() => new ApiFailure(503, "misconfigured", "No master key.")),
    );
    expect(await screen.findByText("An operator is needed")).toBeTruthy();
    expect(screen.queryByText(/shorter range/)).toBeNull();
  });

  it("says Not found for a project that is gone", async () => {
    renderApp(
      STATS,
      routes(() => new ApiFailure(404, "not_found", "Project not found.")),
    );
    expect(await screen.findByText("Not found in this workspace")).toBeTruthy();
  });

  it("keeps the numbers and says they may be stale when a refresh fails", async () => {
    let calls = 0;
    renderApp(
      STATS,
      routes(() => {
        calls += 1;
        return calls === 1 ? answer() : new ApiFailure(500, "internal", "The store failed.");
      }),
    );
    await totals();
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await screen.findByRole("alert");
    expect(screen.getByText("What is shown may be out of date.")).toBeTruthy();
    expect(await totalsText()).toContain("Runs1,204");
  });

  it("hands the keyboard to Refresh when Try again goes away", async () => {
    let calls = 0;
    renderApp(
      STATS,
      routes(() => {
        calls += 1;
        return calls === 1 ? new ApiFailure(500, "internal", "The store failed.") : answer();
      }),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Refresh" })),
    );
  });
});

describe("running spans", () => {
  it("counts open runs in volume and draws no latency for a bucket without one", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, {
            run_count: 4,
            error_count: 0,
            error_rate: 0,
            total_tokens: 0,
          }),
          buckets: [bucket(START, { run_count: 4, error_rate: 0 })],
        }),
      ),
    );
    const text = await totalsText();
    expect(text).toContain("Runs4");
    expect(text).toContain("p50-");
    expect(text).toContain("p99-");
    expect(screen.getByText(/Open runs count in volume/)).toBeTruthy();
  });
});

describe("large data", () => {
  it("shows a null cost and quantile as unknown, never as 0", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 2, error_count: 0, error_rate: 0 }),
          buckets: [bucket(START, { run_count: 2, error_rate: 0 })],
          feedback_stats: {},
          project_feedback_stats: {},
        }),
      ),
    );
    const text = await totalsText();
    expect(text).toContain("Cost-");
    expect(text).not.toMatch(/Cost\$0/);
    expect(screen.getAllByText("max -").length).toBeGreaterThan(0);
  });

  it("says when quantiles may be estimates, only above 8,192 observations", async () => {
    const { queryClient } = renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 8192, error_count: 0, error_rate: 0 }),
        }),
      ),
    );
    await totals();
    expect(screen.queryByText(/estimates/)).toBeNull();
    queryClient.clear();
  });

  it("names the estimate above the limit", async () => {
    renderApp(
      STATS,
      routes(() =>
        answer({
          totals: bucket(START, { run_count: 8193, error_count: 0, error_rate: 0 }),
        }),
      ),
    );
    await totals();
    expect(screen.getByText(/quantiles are estimates/)).toBeTruthy();
  });

  it("draws a dense 2,000 buckets as one path per series, not one element per bucket", async () => {
    const dense = Array.from({ length: 2000 }, (_, index) =>
      bucket(new Date(Date.UTC(2026, 10, 7) + index * 60_000).toISOString(), {
        run_count: 1,
        error_rate: 0,
      }),
    );
    renderApp(
      STATS,
      routes(() =>
        answer({ interval: "1m", buckets: dense, feedback_stats: {}, project_feedback_stats: {} }),
      ),
    );
    await totals();
    const figures = document.querySelectorAll("figure");
    expect(figures).toHaveLength(6);
    expect(figures[0]?.querySelectorAll("path")).toHaveLength(1);
  });
});
