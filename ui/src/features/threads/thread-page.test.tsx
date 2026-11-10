import { onlineManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  rootlessTrace,
  run,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type ThreadDetail = components["schemas"]["ThreadDetail"];
type ThreadSummary = components["schemas"]["ThreadSummary"];
type RunSummary = components["schemas"]["RunSummary"];
type Feedback = components["schemas"]["Feedback"];

const THREAD_ID = "support-8213";
const AT = (id: string = THREAD_ID) =>
  `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/threads/${encodeURIComponent(id)}`;

function summary(fields: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: THREAD_ID,
    project_id: PROJECT_ID,
    turn_count: 2,
    rootless_turn_count: 0,
    error_count: 0,
    rootless_error_turn_count: 0,
    first_start_time: "2026-11-07T11:50:00.000000Z",
    last_start_time: "2026-11-07T11:58:00.000000Z",
    last_end_time: "2026-11-07T11:58:03.100000Z",
    total_tokens: 2874,
    total_cost: 0.0018,
    first_inputs_preview: '{"q":"hello"}',
    last_outputs_preview: '{"a":"bye"}',
    ...fields,
  };
}

const turn = (fields: Partial<RunSummary> = {}): RunSummary =>
  run({
    inputs_preview: '{"q":"hello"}',
    outputs_preview: '{"a":"bye"}',
    ...fields,
  });

const detail = (
  turns: RunSummary[],
  next_cursor: string | null = null,
  thread: ThreadSummary = summary(),
): ThreadDetail => ({ thread, turns, rootless_traces: [], next_cursor });

type DetailRoute = NonNullable<FakeRoutes["GET /projects/{project_id}/threads/{thread_id}"]>;
type FeedbackRoute = NonNullable<FakeRoutes["GET /feedback"]>;

const routes = (read: DetailRoute, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /feedback": () => ({ items: [], next_cursor: null }),
    "GET /feedback-configs": () => ({ items: [] }),
    "GET /projects/{project_id}/threads/{thread_id}": read,
    ...extra,
  }) satisfies FakeRoutes;

const reads = (api: ReturnType<typeof renderApp>["api"]) =>
  api.requestsTo("GET /projects/{project_id}/threads/{thread_id}");

const useTheClock = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

const turnsList = () => screen.findByRole("list", { name: "Turns" });
const turnItems = async () => within(await turnsList()).getAllByRole("listitem");
const mainText = () => document.querySelector("main")?.textContent ?? "";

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

describe("the page", () => {
  it("reads the thread, and shows its summary and turns in start order", async () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-11-07T12:00:00.000Z"));
    const first = turn({ name: "first_turn", inputs_preview: '{"q":"one"}' });
    const second = turn({ name: "second_turn", outputs_preview: '{"a":"two"}' });
    const { api } = renderApp(
      AT(),
      routes(() => detail([first, second])),
    );
    const items = await turnItems();
    expect(items).toHaveLength(2);
    expect(within(items[0] as HTMLElement).getByRole("heading", { name: "Turn 1" })).toBeTruthy();
    expect(items[0]?.textContent).toMatch(/first_turn/);
    expect(items[0]?.textContent).toMatch(/\{"q":"one"\}/);
    expect(items[1]?.textContent).toMatch(/second_turn/);
    expect(items[1]?.textContent).toMatch(/\{"a":"two"\}/);

    const facts = (document.querySelector("dl") as HTMLElement).textContent;
    expect(facts).toMatch(/Turns2/);
    expect(facts).toMatch(/Errors0/);
    expect(facts).toMatch(/Tokens2,874/);
    expect(facts).toMatch(/Cost\$0\.0018/);
    expect(facts).toMatch(/Last active2 min ago/);

    const request = reads(api)[0];
    expect(request?.path).toBe(`/projects/${PROJECT_ID}/threads/${THREAD_ID}`);
    expect(request?.headers.get("x-workspace-id")).toBe(WORKSPACE_ID);
    expect(request?.query.get("limit")).toBe("50");
    expect(request?.query.has("cursor")).toBe(false);
  });

  it("names itself after the thread, with a way back to the list", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()])),
    );
    await turnsList();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(THREAD_ID);
    expect(screen.getByRole("link", { name: "All threads" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/threads`,
    );
  });

  it("carries a free-text thread id through the route and the API path", async () => {
    const id = "a/b c%d?e#f";
    const { api } = renderApp(
      AT(id),
      routes(() => detail([turn()])),
    );
    await turnsList();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(id);
    expect(reads(api)[0]?.path).toBe(`/projects/${PROJECT_ID}/threads/a%2Fb%20c%25d%3Fe%23f`);
  });

  it("links each turn to its own trace", async () => {
    const one = turn({ trace_id: "00000000-0000-4000-8000-0000000000d1" });
    renderApp(
      AT(),
      routes(() => detail([one])),
    );
    await turnsList();
    expect(screen.getByRole("link", { name: "Open trace of turn 1" }).getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/${one.trace_id}`,
    );
  });

  it("labels the figures on a turn's line, and says which are missing", async () => {
    const failed = turn({
      status: "error",
      latency_ms: null,
      total_tokens: null,
      total_cost: null,
      outputs_preview: null,
    });
    renderApp(
      AT(),
      routes(() =>
        detail([turn({ latency_ms: 3100, total_tokens: 2874, total_cost: 0.0018 }), failed]),
      ),
    );
    const [done, broken] = (await turnItems()) as [HTMLElement, HTMLElement];
    expect(done.textContent).toMatch(/Duration 3\.10 s/);
    expect(done.textContent).toMatch(/Tokens 2,874/);
    expect(done.textContent).toMatch(/Cost \$0\.0018/);
    expect(broken.textContent).toMatch(/Duration -/);
    expect(broken.textContent).toMatch(/Tokens -/);
    expect(broken.textContent).toMatch(/Cost -/);
  });

  it("counts a failed turn in the header in accent, with the turn's error beside it", async () => {
    const failed = turn({
      status: "error",
      error_preview: '"boom"',
      outputs_preview: null,
    });
    renderApp(
      AT(),
      routes(() => detail([failed], null, summary({ error_count: 1 }))),
    );
    const [item] = await turnItems();
    expect(within(item as HTMLElement).getByText("error").className).toContain("text-accent");
    expect(within(item as HTMLElement).getByText('"boom"').className).toContain("bg-soft");
    expect(document.querySelector("header output")?.textContent).toBe("1 turn failed");
  });

  it("uses no accent when nothing failed", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()])),
    );
    await turnsList();
    expect(document.querySelector("main .text-accent:not(:empty)")).toBeNull();
  });

  it("reads a missing cost and tokens as unknown, never 0", async () => {
    const thread = summary({ total_tokens: null, total_cost: null });
    renderApp(
      AT(),
      routes(() => detail([turn({ total_tokens: null, total_cost: null })], null, thread)),
    );
    await turnsList();
    const facts = (document.querySelector("dl") as HTMLElement).textContent;
    expect(facts).toMatch(/Tokens-/);
    expect(facts).toMatch(/Cost-/);
  });

  it("renders a preview as text, never as markup", async () => {
    const html = '{"q":"<img src=x onerror=alert(1)><b>bold</b>"}';
    renderApp(
      AT(),
      routes(() => detail([turn({ inputs_preview: html })])),
    );
    const [item] = await turnItems();
    expect(item?.textContent).toContain(html);
    expect(item?.querySelector("img, b")).toBeNull();
  });

  it("says when a preview is cut at the limit, and sends the reader to the trace", async () => {
    const cut = "é".repeat(2048);
    renderApp(
      AT(),
      routes(() => detail([turn({ inputs_preview: cut, outputs_preview: "short" })])),
    );
    const [item] = await turnItems();
    expect(within(item as HTMLElement).getByText(/The trace has the rest/)).toBeTruthy();
    expect(within(item as HTMLElement).getAllByText(/The trace has the rest/)).toHaveLength(1);
  });

  it("counts a preview in scalar values, as the contract cuts it, not UTF-16 units", async () => {
    // 2,048 UTF-16 units but 1,024 scalar values, so this one was not cut.
    const whole = "\u{1F600}".repeat(1024);
    renderApp(
      AT(),
      routes(() => detail([turn({ inputs_preview: whole, outputs_preview: "short" })])),
    );
    const [item] = await turnItems();
    expect(item?.textContent).toContain(whole);
    expect(within(item as HTMLElement).queryByText(/The trace has the rest/)).toBeNull();
  });

  it("says what the last end is, never the last start under its name", async () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-11-07T12:00:00.000Z"));
    renderApp(
      AT(),
      routes(() => detail([turn()], null, summary({ last_end_time: "2026-11-07T11:45:00Z" }))),
    );
    await turnsList();
    const facts = (document.querySelector("dl") as HTMLElement).textContent;
    expect(facts).toMatch(/Last active2 min ago/);
    expect(facts).toMatch(/Last known end15 min ago/);
  });
});

describe("a rootless turn", () => {
  const head = (fields: Partial<RunSummary> = {}) =>
    turn({
      is_root: false,
      name: "lookup",
      status: "success",
      latency_ms: 120,
      error_preview: '"a child failed"',
      total_tokens: 3,
      total_cost: 0.01,
      inputs_preview: '{"child":"text"}',
      outputs_preview: '{"child":"out"}',
      ...fields,
    });

  const answer = (
    item: RunSummary,
    trace = rootlessTrace(item, { total_tokens: 77, total_cost: 0.5 }),
    thread: ThreadSummary = summary({ rootless_turn_count: 1 }),
  ): ThreadDetail => ({ thread, turns: [item], rootless_traces: [trace], next_cursor: null });

  it("reads its outcome from rootless_traces, never from its head run", async () => {
    renderApp(
      AT(),
      routes(() => answer(head())),
    );
    const [item] = await turnItems();
    const turnBox = within(item as HTMLElement);

    expect(turnBox.queryByText("ok")).toBeNull();
    expect(turnBox.queryByText('"a child failed"')).toBeNull();
    expect(turnBox.getByText("Duration").parentElement?.textContent).toBe("Duration unknown");
    expect(turnBox.getByText("Tokens").parentElement?.textContent).toBe("Tokens 77");
    expect(turnBox.getByText("Cost").parentElement?.textContent).toBe("Cost $0.5000");
    // The head's previews are a child's, so input and output are unknown, not "No output".
    expect(turnBox.getAllByText("unknown")).toHaveLength(4);
    expect(turnBox.queryByText('{"child":"text"}')).toBeNull();
    expect(turnBox.queryByText("No output")).toBeNull();
  });

  it("reads its root state in muted and its failures in accent", async () => {
    const headRun = head();
    renderApp(
      AT(),
      routes(() =>
        answer(headRun, rootlessTrace(headRun, { root_state: "absent", error_run_count: 2 })),
      ),
    );
    const [item] = await turnItems();
    const turnBox = within(item as HTMLElement);

    const word = turnBox.getByText("no root received");
    expect(word.className.split(" ")).toContain("text-muted");
    expect(word.className.split(" ")).not.toContain("text-accent");
    expect(turnBox.getByText("2 failed").className.split(" ")).toContain("text-accent");
  });

  it("keeps a rootless turn's outcome once a later page is loaded", async () => {
    const headRun = head();
    const firstPage: ThreadDetail = {
      ...answer(headRun, rootlessTrace(headRun, { total_tokens: 77, total_cost: 0.5 })),
      next_cursor: "page-2",
    };
    renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") === "page-2"
          ? detail([turn({ is_root: true, name: "later" })])
          : firstPage,
      ),
    );
    await turnItems();

    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(2));

    const [item] = await turnItems();
    const turnBox = within(item as HTMLElement);
    expect(turnBox.getByText("root not received yet")).toBeTruthy();
    expect(turnBox.getByText("Tokens").parentElement?.textContent).toBe("Tokens 77");
    expect(turnBox.getByText("Cost").parentElement?.textContent).toBe("Cost $0.5000");
  });

  it("leaves a root turn as it was", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn({ is_root: true })])),
    );
    const [item] = await turnItems();

    expect(within(item as HTMLElement).getByText("ok")).toBeTruthy();
    expect(within(item as HTMLElement).queryByText("unknown")).toBeNull();
  });

  it("names rootless turns in the summary, apart and never added in", async () => {
    const item = head();
    renderApp(
      AT(),
      routes(() =>
        answer(
          item,
          rootlessTrace(item, { error_run_count: 1 }),
          summary({
            turn_count: 3,
            rootless_turn_count: 1,
            error_count: 1,
            rootless_error_turn_count: 1,
          }),
        ),
      ),
    );
    await turnsList();

    const facts = (document.querySelector("dl") as HTMLElement).textContent;
    expect(facts).toMatch(/Turns3, 1 rootless/);
    expect(facts).toMatch(/Errors1, 1 rootless/);
    expect(document.querySelector("header output")?.textContent).toBe(
      "1 turn failed, 1 rootless with a failed run",
    );
  });

  it("names only rootless failures when no root turn failed", async () => {
    renderApp(
      AT(),
      routes(() => answer(head(), undefined, summary({ rootless_error_turn_count: 2 }))),
    );
    await turnsList();

    expect(document.querySelector("header output")?.textContent).toBe(
      "2 rootless with a failed run",
    );
  });

  it("polls while its root is awaited, and stops once it is absent", async () => {
    useTheClock();
    let absent = false;
    const item = head();
    const { api } = renderApp(
      AT(),
      routes(() =>
        answer(item, rootlessTrace(item, { root_state: absent ? "absent" : "awaiting" })),
      ),
    );
    await turnsList();
    expect(reads(api)).toHaveLength(1);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(reads(api)).toHaveLength(2);
    absent = true;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(reads(api)).toHaveLength(3);
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(reads(api)).toHaveLength(3);
  });
});

describe("states", () => {
  it("shows Loading in place of the turns", async () => {
    renderApp(
      AT(),
      routes(() => new Promise<ThreadDetail>(() => {})),
    );
    await screen.findByRole("heading", { level: 1, name: THREAD_ID });
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(screen.queryByRole("list", { name: "Turns" })).toBeNull();
    expect(screen.queryByText("Add feedback")).toBeNull();
  });

  it("says a thread with no turns has none to show", async () => {
    renderApp(
      AT(),
      routes(() => detail([])),
    );
    expect(await screen.findByText("This thread has no turns to show")).toBeTruthy();
  });

  it("says a missing thread is not in this workspace, and keeps the way back", async () => {
    renderApp(
      AT(),
      routes(() => new ApiFailure(404, "not_found", "thread not found")),
    );
    await screen.findByText("Not found in this workspace");
    expect(screen.getByRole("link", { name: "All threads" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    expect(screen.queryByText("Add feedback")).toBeNull();
  });

  it("offers a retry when the read fails, with the request id", async () => {
    let calls = 0;
    renderApp(
      AT(),
      routes(() => {
        calls += 1;
        return calls === 1 ? new ApiFailure(500, "internal", "storage failed") : detail([turn()]);
      }),
    );
    await screen.findByText("Something went wrong in orrery");
    expect(screen.getByText("req-test")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await turnsList();
  });

  it("hands the keyboard to the title when the first read's Try again succeeds", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes(() =>
        failing ? new ApiFailure(500, "internal", "storage failed") : detail([turn()]),
      ),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await turnsList();
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });

  it("hands the keyboard to the title when a stale note's Try again succeeds", async () => {
    useTheClock();
    let failing = false;
    renderApp(
      AT(),
      routes(() =>
        failing
          ? new ApiFailure(500, "internal", "storage failed")
          : detail([turn({ status: "pending", end_time: null, latency_ms: null })]),
      ),
    );
    await turnsList();
    failing = true;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() => expect(screen.queryByText(/may be out of date/)).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });

  it("keeps the turns and says they may be stale when a poll fails", async () => {
    useTheClock();
    let failing = false;
    renderApp(
      AT(),
      routes(() =>
        failing
          ? new ApiFailure(503, "internal", "storage failed")
          : detail([
              turn({ status: "pending", end_time: null, latency_ms: null, outputs_preview: null }),
            ]),
      ),
    );
    await turnsList();
    failing = true;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    await screen.findByText(/What is shown may be out of date/);
    expect(await turnItems()).toHaveLength(1);
    expect(screen.getByText("req-test")).toBeTruthy();
  });

  it("reads a 429 the same way, waiting out Retry-After before the next poll", async () => {
    useTheClock();
    let refusing = false;
    const open = turn({ status: "pending", end_time: null, latency_ms: null });
    const { api } = renderApp(
      AT(),
      routes(() =>
        refusing
          ? new ApiFailure(429, "rate_limited", "busy", { headers: { "retry-after": "20" } })
          : detail([open]),
      ),
    );
    await turnsList();
    refusing = true;
    // The client waits Retry-After between its own retries, and gives up after the third.
    await act(() => vi.advanceTimersByTimeAsync(5000 + 3 * 20_000));
    expect(reads(api)).toHaveLength(1 + 4);
    await screen.findByText(/What is shown may be out of date/);
    // The poll waits Retry-After too, not its own 5 s.
    await act(() => vi.advanceTimersByTimeAsync(19_000));
    expect(reads(api)).toHaveLength(5);
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(reads(api)).toHaveLength(6);
  });
});

describe("running spans", () => {
  const open = (fields: Partial<RunSummary> = {}) =>
    turn({
      status: "pending",
      end_time: null,
      latency_ms: null,
      outputs_preview: null,
      ...fields,
    });

  it("reads a pending turn as running, with no latency, and no output yet", async () => {
    renderApp(
      AT(),
      routes(() => detail([open()], null, summary({ last_end_time: null }))),
    );
    const [item] = await turnItems();
    expect(within(item as HTMLElement).getByText("running")).toBeTruthy();
    expect(within(item as HTMLElement).getByText("No output yet")).toBeTruthy();
    expect(document.querySelector("main .text-accent:not(:empty)")).toBeNull();
  });

  it("derives no finished word from the last end of a thread still running", async () => {
    renderApp(
      AT(),
      routes(() =>
        detail([open()], null, summary({ last_end_time: "2026-11-07T11:58:03.100000Z" })),
      ),
    );
    await turnsList();
    expect(mainText()).not.toMatch(/finished|completed|complete\b|done\b/i);
    expect(mainText()).toMatch(/Last known end/);
  });

  it("polls every 5 s while the latest turn is pending, and stops when it ends", async () => {
    useTheClock();
    let ended = false;
    const last = open();
    const { api } = renderApp(
      AT(),
      routes(() =>
        detail([
          turn(),
          ended ? { ...last, status: "success", end_time: "2026-11-07T11:58:03Z" } : last,
        ]),
      ),
    );
    await turnsList();
    expect(reads(api)).toHaveLength(1);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(reads(api)).toHaveLength(2);
    ended = true;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(reads(api)).toHaveLength(3);
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(reads(api)).toHaveLength(3);
  });

  it("reads only the last loaded page on a poll, and the summary comes from it", async () => {
    useTheClock();
    let total = 151;
    const { api } = renderApp(
      AT(),
      routes((request) => {
        const cursor = request.query.get("cursor");
        if (cursor === "page-3") {
          return detail([open()], null, summary({ turn_count: total }));
        }
        return detail(
          [turn()],
          cursor ? "page-3" : "page-2",
          summary({ turn_count: cursor ? 140 : 150 }),
        );
      }),
    );
    await turnsList();
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(2));
    fireEvent.click(await screen.findByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(3));
    expect(reads(api)).toHaveLength(3);
    expect((document.querySelector("dl") as HTMLElement).textContent).toMatch(/Turns151/);

    total = 152;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(reads(api).map((read) => read.query.get("cursor"))).toEqual([
      null,
      "page-2",
      "page-3",
      "page-3",
    ]);
    expect((document.querySelector("dl") as HTMLElement).textContent).toMatch(/Turns152/);
    expect(await turnItems()).toHaveLength(3);
  });

  it("does not poll when an earlier turn is pending and the latest has ended", async () => {
    useTheClock();
    const { api } = renderApp(
      AT(),
      routes(() => detail([open(), turn()])),
    );
    await turnsList();
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(reads(api)).toHaveLength(1);
  });

  it("does not poll while the latest turn has not been read", async () => {
    useTheClock();
    const { api } = renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") ? detail([open()]) : detail([open()], "page-2"),
      ),
    );
    await turnsList();
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(reads(api)).toHaveLength(1);
  });
});

describe("large data", () => {
  const manyTurns = (count: number) =>
    Array.from({ length: count }, (_, index) => turn({ name: `turn-${index}` }));

  it("pages turns by cursor, keeps start order, and numbers them across pages", async () => {
    const first = manyTurns(50);
    const second = [turn({ name: "last-turn" })];
    const { api } = renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") === "page-2"
          ? detail(second)
          : detail(first, "page-2", summary({ turn_count: 51 })),
      ),
    );
    await turnsList();
    expect(await turnItems()).toHaveLength(50);
    expect((document.querySelector("dl") as HTMLElement).textContent).toMatch(/Turns51/);

    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(51));
    expect(reads(api).at(-1)?.query.get("cursor")).toBe("page-2");
    const items = await turnItems();
    expect(items[50]?.textContent).toMatch(/Turn 51.*last-turn/s);
    expect(screen.queryByRole("button", { name: "Load more turns" })).toBeNull();
  });

  it("shows times relative to the read of the page that came last", async () => {
    const now = vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-11-07T12:00:00.000Z"));
    renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") ? detail([turn()]) : detail([turn()], "p2"),
      ),
    );
    await turnsList();
    expect((document.querySelector("dl") as HTMLElement).textContent).toMatch(/Last active2 min/);
    now.mockReturnValue(Date.parse("2026-11-07T12:05:00.000Z"));
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(2));
    expect((document.querySelector("dl") as HTMLElement).textContent).toMatch(/Last active7 min/);
  });

  it("counts the loaded turns in a live region that stays on the page", async () => {
    const first = manyTurns(50);
    const second = manyTurns(50);
    renderApp(
      AT(),
      routes((request) => {
        const cursor = request.query.get("cursor");
        if (cursor === "page-3") {
          return detail([turn()]);
        }
        return cursor === "page-2" ? detail(second, "page-3") : detail(first, "page-2");
      }),
    );
    await turnsList();
    const count = screen.getByText(/turns loaded/).closest("output") as HTMLElement;
    expect(count.textContent).toBe("50 turns loaded, more to load");

    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(100));
    expect(count.isConnected).toBe(true);
    expect(count.textContent).toBe("100 turns loaded, more to load");

    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(101));
    expect(count.textContent).toBe("101 turns loaded");
  });

  it("hands the keyboard to the new turns when Load more goes away", async () => {
    const first = manyTurns(50);
    renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") === "page-2" ? detail([turn()]) : detail(first, "page-2"),
      ),
    );
    await turnsList();
    const button = screen.getByRole("button", { name: "Load more turns" });
    button.focus();
    fireEvent.click(button);
    await waitFor(async () => expect(await turnItems()).toHaveLength(51));
    await waitFor(() =>
      expect(document.activeElement?.getAttribute("aria-label")).toBe("Open trace of turn 51"),
    );
  });

  it("leaves the keyboard where it went if it moved on before the last page came", async () => {
    let answer: (value: ThreadDetail) => void = () => {};
    const { api } = renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor")
          ? new Promise<ThreadDetail>((resolve) => {
              answer = resolve;
            })
          : detail(manyTurns(50), "page-2"),
      ),
    );
    await turnsList();
    const more = screen.getByRole("button", { name: "Load more turns" });
    more.focus();
    fireEvent.click(more);
    await waitFor(() => expect(reads(api)).toHaveLength(2));
    const add = screen.getByRole("button", { name: "Add feedback" });
    add.focus();
    await act(async () => {
      answer(detail([turn()]));
    });
    await waitFor(async () => expect(await turnItems()).toHaveLength(51));
    expect(document.activeElement).toBe(add);
  });

  it("leaves Load more for the next page when that page has more to come", async () => {
    const first = manyTurns(50);
    const second = manyTurns(50);
    renderApp(
      AT(),
      routes((request) => {
        const cursor = request.query.get("cursor");
        return cursor === "page-2" ? detail(second, "page-3") : detail(first, "page-2");
      }),
    );
    await turnsList();
    const button = screen.getByRole("button", { name: "Load more turns" });
    button.focus();
    fireEvent.click(button);
    await waitFor(async () => expect(await turnItems()).toHaveLength(100));
    expect(screen.getByRole("button", { name: "Load more turns" })).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Load more turns" }));
  });

  it("hands the keyboard to Load more when a retried next page leaves more to come", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes((request) => {
        const cursor = request.query.get("cursor");
        if (cursor === "page-2") {
          return failing
            ? new ApiFailure(500, "internal", "storage failed")
            : detail(manyTurns(50), "page-3");
        }
        return detail(manyTurns(50), "page-2");
      }),
    );
    await turnsList();
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(async () => expect(await turnItems()).toHaveLength(100));
    await waitFor(() => expect(screen.queryByText(/may be out of date/)).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Load more turns" }));
  });

  it("hands the keyboard to the new turns when a retried next page was the last", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes((request) => {
        if (request.query.get("cursor")) {
          return failing ? new ApiFailure(500, "internal", "storage failed") : detail([turn()]);
        }
        return detail(manyTurns(50), "page-2");
      }),
    );
    await turnsList();
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(async () => expect(await turnItems()).toHaveLength(51));
    await waitFor(() =>
      expect(document.activeElement?.getAttribute("aria-label")).toBe("Open trace of turn 51"),
    );
  });

  it("reports a failed next page beside its button, after the turns, not above them", async () => {
    renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor")
          ? new ApiFailure(500, "internal", "storage failed")
          : detail(manyTurns(50), "page-2"),
      ),
    );
    const list = await turnsList();
    const button = screen.getByRole("button", { name: "Load more turns" });
    button.focus();
    fireEvent.click(button);
    const note = await screen.findByRole("alert");
    expect(note.textContent).toMatch(/may be out of date/);
    expect(note.textContent).toMatch(/req-test/);
    // The note is further down the page than the list, and Tab reaches Try again next.
    expect(list.compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(button.compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(document.activeElement).toBe(button);
    expect(screen.getAllByText(/What is shown may be out of date/)).toHaveLength(1);
  });

  it("keeps the turns and a retry when the next page fails", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes((request) => {
        if (request.query.get("cursor")) {
          return failing ? new ApiFailure(500, "internal", "storage failed") : detail([turn()]);
        }
        return detail(manyTurns(50), "page-2");
      }),
    );
    await turnsList();
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await screen.findByText(/What is shown may be out of date/);
    expect(await turnItems()).toHaveLength(50);
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(51));
  });
});

describe("a long thread on return", () => {
  const twoPages = async () => {
    const rendered = renderApp(
      AT(),
      routes((request) =>
        request.query.get("cursor") ? detail([turn()]) : detail([turn()], "p2"),
      ),
    );
    await turnsList();
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await waitFor(async () => expect(await turnItems()).toHaveLength(2));
    return rendered;
  };

  it("does not read the pages again when the page comes back", async () => {
    useTheClock();
    const { api, router } = await twoPages();
    const before = reads(api).length;
    await act(() => router.history.push(`/w/${WORKSPACE_ID}/settings/general`));
    await screen.findByRole("heading", { name: "Settings" });
    await act(() => vi.advanceTimersByTimeAsync(5300));
    await act(() => router.history.back());
    await turnsList();
    await act(() => vi.advanceTimersByTimeAsync(50));
    expect(reads(api)).toHaveLength(before);
  });

  it("does not read the pages again when the connection returns", async () => {
    useTheClock();
    const { api } = await twoPages();
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = reads(api).length;
    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(reads(api)).toHaveLength(before);
  });
});

describe("feedback and review queue", () => {
  function entry(fields: Partial<Feedback> = {}): Feedback {
    return {
      id: "00000000-0000-4000-8000-0000000000e1",
      workspace_id: WORKSPACE_ID,
      target: "thread",
      project_id: PROJECT_ID,
      thread_id: THREAD_ID,
      key: "helpful",
      score: 0.75,
      source_type: "app",
      created_at: "2026-11-07T11:58:00.000000Z",
      modified_at: "2026-11-07T11:58:00.000000Z",
      ...fields,
    } as Feedback;
  }

  const feedbackList =
    (items: Feedback[]): FeedbackRoute =>
    () => ({ items, next_cursor: null });

  it("links a model entry to its evaluator's run", async () => {
    const evaluatorRun = "00000000-0000-4000-8000-0000000000e9";
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": feedbackList([
          entry({ source_type: "model", source_run_id: evaluatorRun }),
        ]),
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    const link = await within(section).findByRole("link", { name: "Open the evaluator's run" });
    expect(link.getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/${evaluatorRun}?step=${evaluatorRun}`,
    );
  });

  it("lists feedback on the thread by project and thread id, after the turns", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": feedbackList([entry({ comment: "great" })]),
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    await waitFor(() => expect(section.textContent).toMatch(/helpful/));
    expect(section.textContent).toMatch(/0\.75/);
    expect(section.textContent).toMatch(/great/);
    const request = api.requestsTo("GET /feedback")[0];
    expect(request?.query.get("project_id")).toBe(PROJECT_ID);
    expect(request?.query.get("thread_id")).toBe(THREAD_ID);
    // Feedback sits at the end.
    const turnsEl = await turnsList();
    expect(
      turnsEl.compareDocumentPosition(section) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("says so when the thread has no feedback, and offers to add some", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()])),
    );
    await screen.findByText("No feedback on this thread yet.");
    expect(screen.getByRole("button", { name: "Add feedback" })).toBeTruthy();
  });

  it("shows the per-key summary of the thread and its turns", async () => {
    const thread = summary({
      feedback_stats: { helpful: { n: 4, avg: 0.75 }, labels: { n: 2, avg: null } },
    });
    renderApp(
      AT(),
      routes(() => detail([turn()], null, thread)),
    );
    const head = await screen.findByText("On this thread and its turns");
    expect(head.className).toContain("font-medium");
    const section = screen.getByRole("region", { name: "Feedback" });
    expect(section.textContent).toMatch(/helpful 0\.75 \(4\)/);
    expect(section.textContent).toMatch(/labels - \(2\)/);
  });

  it("reads the feedback configs ahead, before the form opens", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()])),
    );
    await screen.findByRole("region", { name: "Feedback" });
    await waitFor(() => expect(api.requestsTo("GET /feedback-configs").length).toBeGreaterThan(0));
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("shows a failed feedback read in place, and the page keeps working", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": () => new ApiFailure(500, "internal", "feedback failed"),
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    await waitFor(() => expect(section.textContent).toMatch(/Something went wrong in orrery/));
    expect(await turnsList()).toBeTruthy();
  });

  it("hands the keyboard to Add feedback when the feedback read's Try again succeeds", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": () =>
          failing
            ? new ApiFailure(500, "internal", "feedback failed")
            : { items: [entry()], next_cursor: null },
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    const retry = await within(section).findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() => expect(within(section).getAllByRole("listitem").length).toBeGreaterThan(0));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" }));
  });

  it("hands the keyboard to Add feedback when a failed next page's retry goes away", async () => {
    let failing = true;
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": (request) => {
          if (request.query.get("cursor") !== "page-2") {
            return { items: [entry()], next_cursor: "page-2" };
          }
          return failing
            ? new ApiFailure(500, "internal", "feedback failed")
            : { items: [entry({ id: "00000000-0000-4000-8000-0000000000e2" })], next_cursor: null };
        },
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    fireEvent.click(await screen.findByRole("button", { name: "Load more feedback" }));
    const retry = await within(section).findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() => expect(within(section).getAllByRole("listitem")).toHaveLength(2));
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" }));
  });

  it("adds feedback on the thread itself and refreshes the list", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "POST /feedback": () => entry(),
      }),
    );
    await screen.findByText("No feedback on this thread yet.");
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    const before = api.requestsTo("GET /feedback").length;
    const key = await screen.findByRole("combobox", { name: /Key/ });
    expect(document.activeElement).toBe(key);
    fireEvent.change(key, { target: { value: "helpful" } });
    fireEvent.change(screen.getByRole("textbox", { name: "Value" }), {
      target: { value: "very" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
    expect(body.project_id).toBe(PROJECT_ID);
    expect(body.thread_id).toBe(THREAD_ID);
    expect(body.key).toBe("helpful");
    expect(body.value).toBe("very");
    expect(body).not.toHaveProperty("score");
    expect(body.source_type).toBe("app");
    expect(body.run_id).toBeUndefined();
    await waitFor(() => expect(api.requestsTo("GET /feedback").length).toBe(before + 1));
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" })),
    );
  });

  it("re-reads the thread after an add, so its summary counts the new entry", async () => {
    let added = false;
    const { api } = renderApp(
      AT(),
      routes(
        () =>
          detail(
            [turn()],
            null,
            summary({ feedback_stats: { helpful: { n: added ? 2 : 1, avg: 0.5 } } }),
          ),
        {
          "POST /feedback": () => {
            added = true;
            return entry();
          },
        },
      ),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    await waitFor(() => expect(section.textContent).toMatch(/helpful 0\.50 \(1\)/));
    const before = reads(api).length;
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    fireEvent.change(await screen.findByRole("combobox", { name: /Key/ }), {
      target: { value: "helpful" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    await waitFor(() => expect(section.textContent).toMatch(/helpful 0\.50 \(2\)/));
    expect(reads(api).length).toBeGreaterThan(before);
  });

  it("does not re-read the thread when an add is cancelled", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()])),
    );
    await screen.findByText("No feedback on this thread yet.");
    const before = reads(api).length;
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    await screen.findByRole("combobox", { name: /Key/ });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" })),
    );
    expect(reads(api)).toHaveLength(before);
  });

  it("hands the keyboard to Add feedback when Load more feedback goes away", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": (request) =>
          request.query.get("cursor") === "page-2"
            ? { items: [entry({ id: "00000000-0000-4000-8000-0000000000e2" })], next_cursor: null }
            : { items: [entry()], next_cursor: "page-2" },
      }),
    );
    const more = await screen.findByRole("button", { name: "Load more feedback" });
    more.focus();
    fireEvent.click(more);
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Load more feedback" })).toBeNull(),
    );
    expect(api.requestsTo("GET /feedback").at(-1)?.query.get("cursor")).toBe("page-2");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" }));
  });

  it("counts the loaded entries in a live region that stays on the page", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": (request) =>
          request.query.get("cursor") === "page-2"
            ? { items: [entry({ id: "00000000-0000-4000-8000-0000000000e2" })], next_cursor: null }
            : { items: [entry()], next_cursor: "page-2" },
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    const count = (await within(section).findByText(/entry loaded/)).closest(
      "output",
    ) as HTMLElement;
    expect(count.textContent).toBe("1 entry loaded, more to load");
    fireEvent.click(await screen.findByRole("button", { name: "Load more feedback" }));
    await waitFor(() => expect(within(section).getAllByRole("listitem")).toHaveLength(2));
    expect(count.isConnected).toBe(true);
    expect(count.textContent).toBe("2 entries loaded");
  });

  it("leaves the keyboard where it went if it moved on before the last entries came", async () => {
    let answer: (value: components["schemas"]["FeedbackPage"]) => void = () => {};
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": (request) =>
          request.query.get("cursor") === "page-2"
            ? new Promise<components["schemas"]["FeedbackPage"]>((resolve) => {
                answer = resolve;
              })
            : { items: [entry()], next_cursor: "page-2" },
      }),
    );
    const more = await screen.findByRole("button", { name: "Load more feedback" });
    more.focus();
    fireEvent.click(more);
    await waitFor(() => expect(api.requestsTo("GET /feedback")).toHaveLength(2));
    const queue = screen.getByRole("button", { name: "Add to review queue" });
    queue.focus();
    await act(async () => {
      answer({ items: [entry({ id: "00000000-0000-4000-8000-0000000000e2" })], next_cursor: null });
    });
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Load more feedback" })).toBeNull(),
    );
    expect(document.activeElement).toBe(queue);
  });

  it("keeps the entries and a retry when the next feedback page fails", async () => {
    let refused = true;
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /feedback": (request) => {
          if (request.query.get("cursor") !== "page-2") {
            return { items: [entry({ comment: "first page" })], next_cursor: "page-2" };
          }
          return refused
            ? new ApiFailure(500, "internal", "feedback failed")
            : { items: [entry({ id: "00000000-0000-4000-8000-0000000000e2" })], next_cursor: null };
        },
      }),
    );
    const section = await screen.findByRole("region", { name: "Feedback" });
    fireEvent.click(await screen.findByRole("button", { name: "Load more feedback" }));
    await within(section).findByText("What is shown may be out of date.");
    expect(section.textContent).toMatch(/first page/);
    refused = false;
    fireEvent.click(within(section).getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(within(section).getAllByRole("listitem")).toHaveLength(2));
    expect(api.requestsTo("GET /feedback").at(-1)?.query.get("cursor")).toBe("page-2");
    expect(within(section).queryByText("What is shown may be out of date.")).toBeNull();
  });

  it("adds this thread to a review queue as a thread target", async () => {
    const { api } = renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /annotation-queues": () => ({
          items: [
            {
              id: "00000000-0000-4000-8000-0000000000b1",
              workspace_id: WORKSPACE_ID,
              name: "Weekly review",
              rubric: [],
              reservation_seconds: 900,
              created_at: "2026-11-07T00:00:00Z",
              updated_at: "2026-11-07T00:00:00Z",
            } as never,
          ],
          next_cursor: null,
        }),
        "POST /annotation-queues/{queue_id}/items": () => ({ items: [] }),
      }),
    );
    await screen.findByText("No feedback on this thread yet.");
    fireEvent.click(screen.getByRole("button", { name: "Add to review queue" }));
    await screen.findByRole("combobox", { name: "Review queue" });
    fireEvent.click(screen.getByRole("button", { name: "Add to review queue" }));
    await screen.findByText("Added to Weekly review.");
    const request = api.requestsTo("POST /annotation-queues/{queue_id}/items")[0];
    expect(request?.body).toEqual({
      items: [{ target_kind: "thread", project_id: PROJECT_ID, thread_id: THREAD_ID }],
    });
    await waitFor(() =>
      expect(document.activeElement).toBe(
        screen.getByRole("button", { name: "Add to review queue" }),
      ),
    );
  });

  it("says when the workspace has no review queue", async () => {
    renderApp(
      AT(),
      routes(() => detail([turn()]), {
        "GET /annotation-queues": () => ({ items: [], next_cursor: null }),
      }),
    );
    await screen.findByText("No feedback on this thread yet.");
    fireEvent.click(screen.getByRole("button", { name: "Add to review queue" }));
    expect(await screen.findByText("This workspace has no review queues yet.")).toBeTruthy();
  });
});
