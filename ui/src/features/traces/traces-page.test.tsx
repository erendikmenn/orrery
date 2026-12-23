import { focusManager, onlineManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, RawBody, type FakeRequest, type FakeRoutes } from "../../test/fake-api.ts";
import {
  OTHER_PROJECT_ID,
  OTHER_WORKSPACE_ID,
  PROJECT_ID,
  WORKSPACE_ID,
  project,
  rootlessTrace,
  run,
  traceOf,
  tracePageOf,
  workspace,
} from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

type RunQuery = components["schemas"]["RunQuery"];
type RunPage = components["schemas"]["RunPage"];
type RunSummary = components["schemas"]["RunSummary"];

const TRACES = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/traces`;

const page = (items: RunPage["items"], next_cursor: string | null = null): RunPage => ({
  items,
  next_cursor,
});

/**
 * Both reads of the list, from one source of pages: the default view asks queryTraces and
 * a sorted or runs view asks queryRuns, and these tests are about what the page does with
 * what either answers. Tests of what the reads differ in have their own routes below.
 */
const routes = (query: NonNullable<FakeRoutes["POST /runs/query"]>, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () =>
      project(PROJECT_ID, "default", { last_run_start_time: "2026-11-07T11:58:00.000000Z" }),
    "POST /runs/query": query,
    "POST /traces/query": async (request) => {
      const reply = await query(request);
      return reply instanceof ApiFailure || reply instanceof RawBody ? reply : tracePageOf(reply);
    },
    ...extra,
  }) satisfies FakeRoutes;

/** The list's requests in order, whichever read each went to. */
const queries = (api: ReturnType<typeof renderApp>["api"]) =>
  api.requests
    .filter((request) => request.path === "/runs/query" || request.path === "/traces/query")
    .map((request) => request.body as RunQuery);

const lastQuery = (api: ReturnType<typeof renderApp>["api"]) => queries(api).at(-1);

const table = () => screen.findByRole("table", { name: "Traces" });

/** Serves `pages` pages of 50 runs, by cursor. */
const paged = (pages: number): NonNullable<FakeRoutes["POST /runs/query"]> => {
  const items = Array.from({ length: pages }, () => Array.from({ length: 50 }, () => run()));
  return (request) => {
    const at = Number((request.body as RunQuery).cursor ?? 0);
    return page(items[at] ?? [], at + 1 < pages ? String(at + 1) : null);
  };
};

const scrollToEnd = async () => {
  const scroller = (await table()).parentElement as HTMLElement;
  act(() => {
    scroller.scrollTop = 44 * 45;
    fireEvent.scroll(scroller);
  });
};

/** Fake time that still creeps forward, so `findBy` and `waitFor` keep working. */
const useTheClock = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

const pollTick = () => act(() => vi.advanceTimersByTimeAsync(5000));

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("the query", () => {
  it("reads traces of the project in the last 24 hours, newest first, through queryTraces", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    await table();

    expect(api.requestsTo("POST /runs/query")).toHaveLength(0);
    const body = api.requestsTo("POST /traces/query").at(-1)?.body as Record<string, unknown>;
    expect(body.project_ids).toEqual([PROJECT_ID]);
    expect(body.sort).toEqual({ field: "start_time", direction: "desc" });
    expect(body.filter).toBeNull();
    expect(body.search).toBeNull();
    expect(body.limit).toBe(50);
    expect(body).not.toHaveProperty("root_only");
    expect(body).not.toHaveProperty("include_feedback_stats");
    const { from, to } = body.time_range as { from: string; to: string };
    expect(Date.parse(to) - Date.parse(from)).toBe(86_400_000);
  });

  it("reads root runs through queryRuns when another column sorts, and says what is left out", async () => {
    const { api } = renderApp(
      `${TRACES}?sort=latency_ms`,
      routes(() => page([run()])),
    );

    await table();

    expect(api.requestsTo("POST /traces/query")).toHaveLength(0);
    const body = api.requestsTo("POST /runs/query").at(-1)?.body as RunQuery;
    expect(body.root_only).toBe(true);
    expect(body.sort).toEqual({ field: "latency_ms", direction: "desc" });
    expect(screen.getByText(/Traces without a root are not in this sort/)).toBeDefined();
  });

  it("says nothing about a sort in the default view or the runs view", async () => {
    renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    expect(screen.queryByText(/not in this sort/)).toBeNull();
  });

  it("does not claim the runs view leaves rootless traces out of its sort", async () => {
    renderApp(
      `${TRACES}?view=runs&sort=latency_ms`,
      routes(() => page([run({ is_root: false })])),
    );
    await screen.findByRole("table", { name: "Runs" });
    expect(screen.queryByText(/not in this sort/)).toBeNull();
  });

  it("marks a run a root-only list holds because its parent never arrived", async () => {
    const { api } = renderApp(
      `${TRACES}?sort=latency_ms`,
      routes(() =>
        page([
          run({ is_root: false, parent_missing: true, name: "orphan-tool" }),
          run({ id: "00000000-0000-4000-8000-0000000000ff", name: "rooted" }),
        ]),
      ),
    );
    await table();
    expect(queries(api).at(-1)?.root_only).toBe(true);
    const marked = screen.getByRole("link", { name: "orphan-tool" }).closest("[role=row], tr");
    expect(marked?.textContent).toContain("parent missing");
    const rooted = screen.getByRole("link", { name: "rooted" }).closest("[role=row], tr");
    expect(rooted?.textContent).not.toContain("parent missing");
  });

  it("asks queryRuns in the runs view at the default sort too", async () => {
    const { api } = renderApp(
      `${TRACES}?view=runs`,
      routes(() => page([run({ is_root: false })])),
    );
    await screen.findByRole("table", { name: "Runs" });
    expect(api.requestsTo("POST /traces/query")).toHaveLength(0);
    expect(queries(api).at(-1)?.root_only).toBe(false);
  });

  it("treats a sort of Started like the default view", async () => {
    const { api } = renderApp(
      `${TRACES}?dir=asc`,
      routes(() => page([run()])),
    );
    await table();
    const body = api.requestsTo("POST /traces/query").at(-1)?.body as Record<string, unknown>;
    expect(body.sort).toEqual({ field: "start_time", direction: "asc" });
  });

  it("sends the workspace", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    await table();

    expect(api.requestsTo("POST /traces/query")[0]?.headers.get("x-workspace-id")).toBe(
      WORKSPACE_ID,
    );
  });

  it("takes everything from a shared link", async () => {
    const { api } = renderApp(
      `${TRACES}?q=refund&errors=true&range=7d&sort=latency_ms&dir=asc&tag=beta`,
      routes(() => page([run()])),
    );

    await table();

    const body = lastQuery(api);
    expect(body?.search).toBe("refund");
    expect(body?.sort).toEqual({ field: "latency_ms", direction: "asc" });
    expect(body?.filter).toEqual({
      op: "and",
      filters: [
        { op: "eq", field: "status", value: "error" },
        { op: "has_tag", tag: "beta" },
      ],
    });
    const { from, to } = body?.time_range ?? { from: "", to: "" };
    expect(Date.parse(to) - Date.parse(from)).toBe(604_800_000);
  });
});

describe("a row", () => {
  it("shows the values of the design", async () => {
    renderApp(
      TRACES,
      routes(() =>
        page([
          run({
            name: "answer_ticket #48213",
            status: "error",
            latency_ms: 8420,
            total_tokens: 3118,
            total_cost: 0.0021,
          }),
        ]),
      ),
    );

    const row = within(await table())
      .getAllByRole("row")
      .at(1) as HTMLElement;
    const cells = within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells[0]).toBe("answer_ticket #48213");
    expect(cells[1]).toBe("error 1 failed");
    expect(cells.slice(4)).toEqual(["8.42 s", "3,118", "$0.0021"]);
  });

  it("is a real link to its trace", async () => {
    const item = run();
    renderApp(
      TRACES,
      routes(() => page([item])),
    );

    const link = await screen.findByRole("link", { name: item.name ?? "" });

    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/traces/${item.trace_id}`);
  });

  it("opens from a click on its time, which is not the link", async () => {
    const item = run();
    const { router } = renderApp(
      TRACES,
      routes(() => page([item])),
    );
    const time = (await table()).querySelector("time") as HTMLElement;

    expect(time.getAttribute("title")).toBe(item.start_time);
    fireEvent.click(time);

    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/w/${WORKSPACE_ID}/traces/${item.trace_id}`),
    );
  });

  it("reads unnamed when the name has not arrived", async () => {
    renderApp(
      TRACES,
      routes(() => page([run({ name: null })])),
    );

    expect(await screen.findByRole("link", { name: "unnamed" })).toBeDefined();
  });

  it("shows an open run as running, with no latency, and unknown values as missing", async () => {
    renderApp(
      TRACES,
      routes(() =>
        page([
          run({
            status: "pending",
            end_time: null,
            latency_ms: null,
            total_tokens: null,
            total_cost: null,
          }),
        ]),
      ),
    );

    const row = within(await table())
      .getAllByRole("row")
      .at(1) as HTMLElement;
    const cells = within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
    expect(cells[1]).toBe("running");
    expect(cells.slice(4)).toEqual(["-", "-", "-"]);
  });

  it("says whether the answer was wanted, and an evaluator's score when nobody said", async () => {
    const [liked, disliked, judged, silent] = ["liked", "disliked", "judged", "silent"].map(
      (name) => run({ name }),
    ) as [RunSummary, RunSummary, RunSummary, RunSummary];
    const said = (runId: string, score: number, source_type: "app" | "model") => ({
      id: crypto.randomUUID(),
      target: "run" as const,
      run_id: runId,
      key: "correctness",
      score,
      source_type,
      created_at: "2026-11-07T11:59:00.000000Z",
      modified_at: "2026-11-07T11:59:00.000000Z",
    });
    const { api } = renderApp(
      TRACES,
      routes(() => page([liked, disliked, judged, silent]), {
        "GET /feedback": () => ({
          items: [
            // Newer than the reader's word, and still not the reader's.
            said(liked.id, 0.1, "model"),
            said(liked.id, 1, "app"),
            said(disliked.id, 0, "app"),
            said(judged.id, 0.25, "model"),
          ],
          next_cursor: null,
        }),
      }),
    );
    await table();
    await screen.findByText("wanted");
    const answerOf = (name: string) => {
      const row = screen.getByRole("link", { name }).closest('[role="row"]') as HTMLElement;
      return within(row).getAllByRole("cell")[2]?.textContent;
    };
    expect(["liked", "disliked", "judged", "silent"].map(answerOf)).toEqual([
      "wanted",
      "not wanted",
      "scored 0.25",
      "-",
    ]);
    const { query } = api.requestsTo("GET /feedback")[0] as { query: URLSearchParams };
    expect(query.getAll("run_id")).toHaveLength(4);
    expect(query.getAll("key")).toEqual(["correctness"]);
  });

  it("keeps the rows when what was said of them cannot be read", async () => {
    renderApp(
      TRACES,
      routes(() => page([run({ name: "answer" })]), {
        "GET /feedback": () => new ApiFailure(500, "internal", "down"),
      }),
    );
    await table();
    expect(screen.getByRole("link", { name: "answer" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("appears once when pages overlap", async () => {
    const item = run();
    const { api } = renderApp(
      TRACES,
      routes((request) => {
        const body = request.body as RunQuery;
        return body.cursor ? page([item]) : page([item], "next");
      }),
    );

    await waitFor(() => expect(queries(api).length).toBeGreaterThanOrEqual(2));
    await screen.findByText("1", { selector: "span" });

    expect(screen.getAllByRole("link", { name: item.name ?? "" })).toHaveLength(1);
  });
});

describe("what queryTraces says of a trace", () => {
  const traces = (
    items: components["schemas"]["TraceSummary"][],
    nextCursor: string | null = null,
  ) =>
    routes(() => page([]), {
      "POST /traces/query": () => ({ items, next_cursor: nextCursor }),
    });

  const cellsOf = async (name: string) => {
    const row = screen.getByRole("link", { name }).closest('[role="row"]') as HTMLElement;
    return within(row)
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
  };

  it("reads a rootless trace as unknown, in muted, with its root state", async () => {
    const item = rootlessTrace(run({ name: "a child" }), {
      error_run_count: 0,
      root_state: "awaiting",
    });
    renderApp(TRACES, traces([item]));

    await screen.findByRole("link", { name: "a child" });

    const cells = await cellsOf("a child");
    expect(cells[0]).toBe("a child root not received yet");
    expect(cells[1]).toBe("unknown");
    expect(cells[4]).toBe("unknown");
    const word = screen.getByText("root not received yet");
    expect(word.className.split(" ")).toContain("text-muted");
    expect(word.className.split(" ")).not.toContain("text-accent");
    expect(screen.getAllByText("unknown").map((node) => node.className.split(" "))).toEqual([
      expect.arrayContaining(["text-muted"]),
      expect.arrayContaining(["text-muted"]),
    ]);
  });

  it("reads a trace whose root never came as no root received, and never as a failure", async () => {
    renderApp(
      TRACES,
      traces([
        rootlessTrace(run({ name: "orphan" }), { root_state: "absent", error_run_count: 0 }),
      ]),
    );

    await screen.findByRole("link", { name: "orphan" });

    const word = screen.getByText("no root received");
    expect(word.className.split(" ")).toContain("text-muted");
    expect(word.className.split(" ")).not.toContain("text-accent");
    expect(screen.queryByText(/failed/)).toBeNull();
    expect(screen.queryByText("error")).toBeNull();
  });

  it("never reads a rootless trace's latency as - or its status as ok", async () => {
    renderApp(
      TRACES,
      traces([rootlessTrace(run({ name: "open" }), { status: null, latency_ms: null })]),
    );

    await screen.findByRole("link", { name: "open" });

    const cells = await cellsOf("open");
    expect(cells[1]).toBe("unknown");
    expect(cells[4]).toBe("unknown");
    expect(cells[4]).not.toBe("-");
    expect(screen.queryByText("ok")).toBeNull();
  });

  it("reads the latency of a trace whose root never came as unknown, never -", async () => {
    renderApp(
      TRACES,
      traces([
        rootlessTrace(run({ name: "orphan" }), {
          root_state: "absent",
          status: null,
          latency_ms: null,
        }),
      ]),
    );

    await screen.findByRole("link", { name: "orphan" });

    const cells = await cellsOf("orphan");
    expect(cells[4]).toBe("unknown");
  });

  it("reads failed runs in accent beside unknown", async () => {
    renderApp(
      TRACES,
      traces([
        rootlessTrace(run({ name: "partly failed" }), { error_run_count: 2, root_state: "absent" }),
      ]),
    );

    await screen.findByRole("link", { name: "partly failed" });

    const failed = screen.getByText("2 failed");
    expect(failed.className.split(" ")).toContain("text-accent");
    expect((await cellsOf("partly failed"))[1]).toBe("unknown 2 failed");
  });

  it("keeps a trace's own row ok with a failed child in Errors only", async () => {
    const { api } = renderApp(
      `${TRACES}?errors=true`,
      traces([traceOf(run({ name: "ok root" }), { error_run_count: 1 })]),
    );

    await screen.findByRole("link", { name: "ok root" });

    expect((await cellsOf("ok root"))[1]).toBe("ok 1 failed");
    const body = api.requestsTo("POST /traces/query").at(-1)?.body as Record<string, unknown>;
    expect(body.filter).toEqual({ op: "eq", field: "status", value: "error" });
  });

  it("shows no root state or failure on a rooted trace", async () => {
    renderApp(TRACES, traces([traceOf(run({ name: "rooted" }))]));

    await screen.findByRole("link", { name: "rooted" });

    expect(screen.queryByText("root not received yet")).toBeNull();
    expect(screen.queryByText("no root received")).toBeNull();
    expect(screen.queryByText(/failed/)).toBeNull();
    expect((await cellsOf("rooted"))[4]).toBe("3.10 s");
  });

  it("links a rootless row to its trace, not the head", async () => {
    const head = run({ name: "head" });
    const item = rootlessTrace(head, { trace_id: "00000000-0000-4000-8000-00000000abcd" });
    renderApp(TRACES, traces([item]));

    const link = await screen.findByRole("link", { name: "head" });

    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/traces/${item.trace_id}`);
  });

  it("shows a trace once when its root moved it between pages", async () => {
    const before = rootlessTrace(run({ name: "moved" }));
    const after = traceOf(run({ name: "moved" }), {
      trace_id: before.trace_id,
      head_run_id: "00000000-0000-4000-8000-00000000eeee",
    });
    const { api } = renderApp(TRACES, {
      ...routes(() => page([])),
      "POST /traces/query": (request) =>
        (request.body as RunQuery).cursor
          ? { items: [after], next_cursor: null }
          : { items: [before], next_cursor: "next" },
    });

    await waitFor(() =>
      expect(api.requestsTo("POST /traces/query").length).toBeGreaterThanOrEqual(2),
    );

    expect(screen.getAllByRole("link", { name: "moved" })).toHaveLength(1);
  });

  it("says in the Filters panel that a trace matches when any of its runs does", async () => {
    renderApp(TRACES, traces([traceOf(run())]));

    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));

    expect(screen.getByText("A trace matches when any of its runs matches.")).toBeDefined();
  });

  it("does not say so where the list is read from queryRuns", async () => {
    renderApp(
      `${TRACES}?view=runs`,
      routes(() => page([run({ is_root: false })])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));

    expect(screen.queryByText("A trace matches when any of its runs matches.")).toBeNull();
  });

  it("has no Failed or root word in the runs view, whose rows are runs", async () => {
    renderApp(
      `${TRACES}?view=runs`,
      routes(() => page([run({ is_root: false, status: "error", name: "step" })])),
    );

    await screen.findByRole("table", { name: "Runs" });

    expect((await cellsOf("step"))[1]).toBe("error");
    expect(screen.queryByText("root not received yet")).toBeNull();
  });

  it("refuses a filter on queryTraces in the panel, as on queryRuns", async () => {
    renderApp(
      `${TRACES}?tag=beta`,
      routes(() => page([]), {
        "POST /traces/query": () =>
          new ApiFailure(400, "invalid_request", "the filter has too many levels", {
            details: { field: "filter" },
          }),
      }),
    );

    expect((await screen.findByRole("alert")).textContent).toBe("the filter has too many levels");
    expect(screen.getByRole("form", { name: "Filters" })).toBeDefined();
  });

  it("shows a read failure of queryTraces, and retries", async () => {
    let failing = true;
    renderApp(
      TRACES,
      routes(() => page([]), {
        "POST /traces/query": () =>
          failing
            ? new ApiFailure(500, "internal", "the read failed")
            : { items: [traceOf(run({ name: "back" }))], next_cursor: null },
      }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("the read failed");

    failing = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("link", { name: "back" })).toBeDefined();
  });
});

describe("the count", () => {
  it("says how many rows are loaded, and never claims a total", async () => {
    renderApp(
      TRACES,
      routes(() => page([run(), run()])),
    );

    await table();

    expect(screen.getByText(/loaded/).textContent).toBe("2 loaded");
  });

  it("tells a screen reader how many rows a search found, from a region already there", async () => {
    renderApp(
      TRACES,
      routes((request) => ((request.body as RunQuery).search ? page([]) : page([run()]))),
    );
    await table();
    const region = screen.getByText(/loaded/);
    expect(region.tagName).toBe("OUTPUT");
    expect(region.textContent).toBe("1 loaded");

    fireEvent.change(screen.getByRole("searchbox"), { target: { value: "nothing" } });

    await screen.findByText("Nothing matches these filters");
    expect(region.isConnected).toBe(true);
    expect(region.textContent).toBe("0 loaded");
  });

  it("says when there is more", async () => {
    const hold = new Promise<never>(() => {});
    renderApp(
      TRACES,
      routes((request) => ((request.body as RunQuery).cursor ? hold : page([run()], "next"))),
    );

    await table();

    expect(screen.getByText(/loaded/).textContent).toBe("1 loaded, more to load");
  });
});

describe("a project that does not exist", () => {
  const missing = {
    "GET /projects/{project_id}": () => new ApiFailure(404, "not_found", "project not found"),
  } satisfies FakeRoutes;

  it("shows only that it was not found, with no count beside it", async () => {
    renderApp(
      TRACES,
      routes(() => page([]), missing),
    );

    expect(await screen.findByText("Not found in this workspace")).toBeDefined();
    expect(screen.queryByText(/loaded/)).toBeNull();
    for (const region of screen.getAllByRole("status")) {
      expect(region.textContent).toBe("");
    }
  });

  it("says so in a link with filters, which have nothing to clear", async () => {
    renderApp(
      `${TRACES}?q=refund&errors=true`,
      routes(() => page([]), missing),
    );

    expect(await screen.findByText("Not found in this workspace")).toBeDefined();
    expect(screen.queryByText("Nothing matches these filters")).toBeNull();
    expect(screen.queryByRole("button", { name: "Clear filters" })).toBeNull();
    expect(screen.queryByText(/loaded/)).toBeNull();
  });

  it("gives no count before the project has answered", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => new Promise<never>(() => {}),
      }),
    );

    await waitFor(() => expect(queries(api)).toHaveLength(1));
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    expect(screen.getByText("Loading ...")).toBeDefined();
    expect(screen.queryByText(/loaded/)).toBeNull();
  });

  it("says so for an id that is not a UUID, which the run query refuses", async () => {
    renderApp(
      TRACES,
      routes(
        () =>
          new ApiFailure(400, "invalid_request", "project_ids[0]: UUID parsing failed", {
            details: { field: "project_ids[0]" },
          }),
        missing,
      ),
    );

    expect(await screen.findByText("Not found in this workspace")).toBeDefined();
    expect(screen.queryByText("The request was refused")).toBeNull();
    expect(screen.queryByText(/loaded/)).toBeNull();
  });

  it("waits for the project rather than show a refusal it may replace", async () => {
    renderApp(
      TRACES,
      routes(
        () =>
          new ApiFailure(400, "invalid_request", "project_ids[0]: UUID parsing failed", {
            details: { field: "project_ids[0]" },
          }),
        { "GET /projects/{project_id}": () => new Promise<never>(() => {}) },
      ),
    );

    expect(await screen.findByText("Loading ...")).toBeDefined();
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    expect(screen.queryByRole("alert")).toBeNull();
  });

  describe("once it has said so", () => {
    beforeEach(() => useTheClock());
    afterEach(() => vi.useRealTimers());

    it("stops asking for the list", async () => {
      const { api } = renderApp(
        TRACES,
        routes(() => page([]), missing),
      );
      await screen.findByText("Not found in this workspace");
      const reads = queries(api).length;

      await pollTick();
      await pollTick();
      await pollTick();

      expect(queries(api)).toHaveLength(reads);
    });

    it("keeps saying so when a later read of the list fails", async () => {
      let failing = false;
      const { api } = renderApp(
        TRACES,
        routes(() => (failing ? new ApiFailure(500, "internal", "ch down") : page([])), missing),
      );
      await screen.findByText("Not found in this workspace");

      failing = true;
      const reads = queries(api).length;
      // Past the 5 s a page counts as fresh, so the return of the connection reads again.
      await act(() => vi.advanceTimersByTimeAsync(6000));
      await act(async () => {
        onlineManager.setOnline(false);
        onlineManager.setOnline(true);
        await vi.advanceTimersByTimeAsync(50);
      });

      expect(queries(api).length).toBeGreaterThan(reads);
      expect(screen.getByText("Not found in this workspace")).toBeDefined();
      expect(screen.queryByText("Something went wrong in orrery")).toBeNull();
    });
  });

  it("keeps the count when the project could not be read for another reason", async () => {
    renderApp(
      TRACES,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => new ApiFailure(500, "internal", "the read failed"),
      }),
    );

    expect((await screen.findByRole("alert")).textContent).toContain("the read failed");
    expect(screen.getByText(/loaded/).textContent).toBe("0 loaded");
  });
});

describe("the project read behind the list", () => {
  /** The shell's own read of the project is the one this page leaves alone. */
  const projectReads = (api: ReturnType<typeof renderApp>["api"]) =>
    api.requestsTo("GET /projects/{project_id}").length;

  it("is not made for a list with rows", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    await table();
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    expect(projectReads(api)).toBe(1);
  });

  it("is not made for a list that failed for another reason", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => new ApiFailure(500, "internal", "ch down")),
    );

    expect((await screen.findByRole("alert")).textContent).toContain("ch down");
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));

    expect(projectReads(api)).toBe(1);
  });

  it("does not hide that filters matched nothing when it fails", async () => {
    renderApp(
      `${TRACES}?q=refund`,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => new ApiFailure(500, "internal", "the read failed"),
      }),
    );

    expect(await screen.findByText("Nothing matches these filters")).toBeDefined();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("search and filters", () => {
  it("searches after typing stops, and keeps it in the URL", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.change(await screen.findByRole("searchbox", { name: "Search traces" }), {
      target: { value: "refund" },
    });

    await waitFor(() => expect(lastQuery(api)?.search).toBe("refund"));
    expect(router.state.location.search).toEqual({ q: "refund" });
  });

  it("shows the search of a shared link in the box", async () => {
    renderApp(
      `${TRACES}?q=refund`,
      routes(() => page([run()])),
    );

    const box = await screen.findByRole<HTMLInputElement>("searchbox");

    expect(box.value).toBe("refund");
  });

  it("narrows to the answers that were not wanted, and back", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    const toggle = await screen.findByRole("button", { name: "Not wanted" });
    await table();
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(lastQuery(api)?.filter).toEqual({
        op: "feedback",
        key: "correctness",
        score_op: "lt",
        score: 0.5,
      }),
    );
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(router.state.location.search).toEqual({ unwanted: true });
    fireEvent.click(toggle);
    await waitFor(() => expect(router.state.location.search).toEqual({}));
  });

  it("toggles Errors only, in accent while pressed", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    const toggle = await screen.findByRole("button", { name: "Errors only" });

    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(toggle);

    await waitFor(() =>
      expect(lastQuery(api)?.filter).toEqual({ op: "eq", field: "status", value: "error" }),
    );
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(toggle.className).toContain("aria-pressed:text-accent");
  });

  it("marks a pressed toggle by more than colour", async () => {
    renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    const errors = await screen.findByRole("button", { name: "Errors only" });
    const every = screen.getByRole("button", { name: "Every run" });

    // soft, because paper accent on sel is 4.28:1. The underline survives forced colours.
    expect(errors.className).toContain("aria-pressed:bg-soft");
    expect(errors.className).toContain("aria-pressed:underline");
    expect(every.className).toContain("aria-pressed:bg-sel");
    expect(every.className).toContain("aria-pressed:underline");
  });

  it("applies the Filters panel in one go, and keeps it in the URL", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));
    fireEvent.change(screen.getByLabelText("Run type"), { target: { value: "llm" } });
    fireEvent.change(screen.getByLabelText("Latency at least (s)"), { target: { value: "2" } });
    const before = queries(api).length;
    fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));

    await waitFor(() => expect(queries(api).length).toBeGreaterThan(before));
    expect(lastQuery(api)?.filter).toEqual({
      op: "and",
      filters: [
        { op: "eq", field: "run_type", value: "llm" },
        { op: "gte", field: "latency_ms", value: 2000 },
      ],
    });
    expect(router.state.location.search).toEqual({ run_type: "llm", latency_min: 2 });
    expect(screen.getByRole("button", { name: "Filters (2)" })).toBeDefined();
  });

  it("keeps the search and Errors only when the panel applies", async () => {
    const { router } = renderApp(
      `${TRACES}?q=refund&errors=true`,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));
    fireEvent.change(screen.getByLabelText("Tag"), { target: { value: "beta" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));

    await waitFor(() =>
      expect(router.state.location.search).toEqual({ q: "refund", errors: true, tag: "beta" }),
    );
  });

  it("lets a feedback score be negative, and nothing else", async () => {
    renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));

    expect(screen.getByLabelText("Feedback score at least").getAttribute("min")).toBeNull();
    expect(screen.getByLabelText("Tokens at least").getAttribute("min")).toBe("0");
  });

  it("removes a filter whose field was emptied", async () => {
    const { api } = renderApp(
      `${TRACES}?tag=beta`,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters (1)" }));
    fireEvent.change(screen.getByLabelText("Tag"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));

    await waitFor(() => expect(lastQuery(api)?.filter).toBeNull());
  });

  it("offers every status the URL accepts, so Apply keeps it", async () => {
    const { api } = renderApp(
      `${TRACES}?status=zombie`,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Filters (1)" }));
    const status = screen.getByLabelText<HTMLSelectElement>("Status");
    expect(status.value).toBe("zombie");

    fireEvent.click(screen.getByRole("button", { name: "Apply filters" }));

    await waitFor(() =>
      expect(lastQuery(api)?.filter).toEqual({ op: "eq", field: "status", value: "zombie" }),
    );
  });

  it("marks the panel when the server refuses a filter", async () => {
    renderApp(
      `${TRACES}?tag=beta`,
      routes(
        () =>
          new ApiFailure(400, "invalid_request", "the filter has too many levels", {
            details: { field: "filter" },
          }),
      ),
    );

    const panel = await screen.findByRole("form", { name: "Filters" });

    expect((await within(panel).findByRole("alert")).textContent).toBe(
      "the filter has too many levels",
    );
  });

  it("puts the refusal above the fields, where it is seen on a phone", async () => {
    renderApp(
      `${TRACES}?tag=beta`,
      routes(
        () =>
          new ApiFailure(400, "invalid_request", "the filter has too many levels", {
            details: { field: "filter" },
          }),
      ),
    );

    const alert = await screen.findByRole("alert");

    const position = alert.compareDocumentPosition(screen.getByLabelText("Run type"));
    expect(position & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("lets the Filters button close a refused panel, and keeps the refusal on screen", async () => {
    renderApp(
      `${TRACES}?tag=beta`,
      routes(
        () =>
          new ApiFailure(400, "invalid_request", "the filter has too many levels", {
            details: { field: "filter" },
          }),
      ),
    );
    await screen.findByRole("alert");
    const filters = screen.getByRole("button", { name: "Filters (1)" });

    fireEvent.click(filters);

    expect(screen.queryByRole("form", { name: "Filters" })).toBeNull();
    expect(filters.getAttribute("aria-expanded")).toBe("false");
    expect(screen.getByRole("alert").textContent).toContain("the filter has too many levels");

    fireEvent.click(filters);

    expect(screen.getByRole("form", { name: "Filters" })).toBeDefined();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });
});

describe("the view, sort and range", () => {
  it("reads every run in the runs view, and links to the step", async () => {
    const item = run({ is_root: false, trace_id: "00000000-0000-4000-8000-00000000abcd" });
    const { api } = renderApp(
      `${TRACES}?view=runs`,
      routes(() => page([item])),
    );

    const link = await screen.findByRole("link", { name: item.name ?? "" });

    expect(lastQuery(api)?.root_only).toBe(false);
    expect(link.getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/${item.trace_id}?step=${item.id}`,
    );
    expect(screen.getByRole("heading", { name: "Runs" })).toBeDefined();
  });

  it("changes to the runs view and back", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Every run" }));

    await waitFor(() => expect(lastQuery(api)?.root_only).toBe(false));
  });

  it("sorts on the server, in both directions, from the first page", async () => {
    const { api } = renderApp(
      TRACES,
      routes((request) => ((request.body as RunQuery).cursor ? page([]) : page([run()], "next"))),
    );
    await table();

    fireEvent.click(screen.getByRole("button", { name: "Latency" }));
    await waitFor(() =>
      expect(queries(api).some((body) => body.sort?.field === "latency_ms")).toBe(true),
    );
    const sorted = queries(api).find((body) => body.sort?.field === "latency_ms");
    expect(sorted?.sort?.direction).toBe("desc");
    expect(sorted?.cursor).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /Latency/ }));
    await waitFor(() =>
      expect(queries(api).some((body) => body.sort?.direction === "asc")).toBe(true),
    );
  });

  it("returns to descending on a third click", async () => {
    const { router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    const latency = () => screen.getByRole("button", { name: /Latency/ });

    fireEvent.click(latency());
    await waitFor(() => expect(router.state.location.search).toEqual({ sort: "latency_ms" }));
    fireEvent.click(latency());
    await waitFor(() =>
      expect(router.state.location.search).toEqual({ sort: "latency_ms", dir: "asc" }),
    );
    fireEvent.click(latency());

    await waitFor(() => expect(router.state.location.search).toEqual({ sort: "latency_ms" }));
  });

  it("changes the range", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.change(await screen.findByLabelText("Range"), { target: { value: "1h" } });

    await waitFor(() => {
      const { from, to } = lastQuery(api)?.time_range ?? { from: "", to: "" };
      expect(Date.parse(to) - Date.parse(from)).toBe(3_600_000);
    });
    expect(router.state.location.search).toEqual({ range: "1h" });
  });

  it("keeps Custom open while it is being filled in, and a preset closes it", async () => {
    const { router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    const range = await screen.findByLabelText<HTMLSelectElement>("Range");

    fireEvent.change(range, { target: { value: "custom" } });
    expect(range.value).toBe("custom");
    expect(screen.getByLabelText("From")).toBeDefined();
    expect(router.state.location.search).toEqual({});

    fireEvent.change(range, { target: { value: "24h" } });
    await waitFor(() => expect(screen.queryByLabelText("From")).toBeNull());
    expect(range.value).toBe("24h");
  });

  it("asks for a custom range and sends it as given", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );

    fireEvent.change(await screen.findByLabelText("Range"), { target: { value: "custom" } });
    fireEvent.change(screen.getByLabelText("From"), { target: { value: "2026-11-01T10:00" } });
    fireEvent.change(screen.getByLabelText("To"), { target: { value: "2026-11-02T10:00" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply range" }));

    await waitFor(() =>
      expect(lastQuery(api)?.time_range).toEqual({
        from: new Date("2026-11-01T10:00").toISOString(),
        to: new Date("2026-11-02T10:00").toISOString(),
      }),
    );
  });

  it("shows a custom range in the browser's own time zone", async () => {
    vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(-180);
    renderApp(
      `${TRACES}?range=custom&from=2026-11-01T10:00:00.000Z&to=2026-11-02T10:00:00.000Z`,
      routes(() => page([run()])),
    );

    const from = await screen.findByLabelText<HTMLInputElement>("From");

    expect(from.value).toBe("2026-11-01T13:00");
    expect(screen.getByLabelText<HTMLInputElement>("To").value).toBe("2026-11-02T13:00");
  });

  describe("opening Custom", () => {
    beforeEach(() => {
      useTheClock();
      vi.setSystemTime(new Date("2026-11-07T12:00:30.000Z"));
      vi.spyOn(Date.prototype, "getTimezoneOffset").mockReturnValue(-180);
    });
    afterEach(() => vi.useRealTimers());

    const fields = () => ({
      from: screen.getByLabelText<HTMLInputElement>("From").value,
      to: screen.getByLabelText<HTMLInputElement>("To").value,
    });

    it("fills From and To with the window the list is showing", async () => {
      renderApp(
        `${TRACES}?range=7d`,
        routes(() => page([run()])),
      );

      fireEvent.change(await screen.findByLabelText("Range"), { target: { value: "custom" } });

      expect(fields()).toEqual({ from: "2026-10-31T15:00", to: "2026-11-07T15:00" });
    });

    it("fills them with the default window for a custom link without both ends", async () => {
      renderApp(
        `${TRACES}?range=custom&from=2026-11-01T10:00:00.000Z`,
        routes(() => page([run()])),
      );

      await screen.findByLabelText("From");

      expect(fields()).toEqual({ from: "2026-11-06T15:00", to: "2026-11-07T15:00" });
    });

    it("fills them from the list's own window once the list has stopped polling", async () => {
      renderApp(TRACES, routes(paged(2)));
      await scrollToEnd();
      await screen.findByRole("button", { name: "Refresh" });

      await act(() => vi.advanceTimersByTimeAsync(2 * 3_600_000));
      fireEvent.change(screen.getByLabelText("Range"), { target: { value: "custom" } });

      expect(fields()).toEqual({ from: "2026-11-06T15:00", to: "2026-11-07T15:00" });
    });

    it("does not move the fields while the list polls behind them", async () => {
      const { api } = renderApp(
        TRACES,
        routes(() => page([run()])),
      );
      await table();
      fireEvent.change(screen.getByLabelText("Range"), { target: { value: "custom" } });
      const opened = fields();
      const read = queries(api).length;

      await act(() => vi.advanceTimersByTimeAsync(120_000));

      expect(queries(api).length).toBeGreaterThan(read);
      expect(fields()).toEqual(opened);
    });
  });

  it("refuses a custom range that ends before it starts", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    const before = queries(api).length;

    fireEvent.change(screen.getByLabelText("Range"), { target: { value: "custom" } });
    fireEvent.change(screen.getByLabelText("From"), { target: { value: "2026-11-02T10:00" } });
    fireEvent.change(screen.getByLabelText("To"), { target: { value: "2026-11-01T10:00" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply range" }));

    const refusal = await screen.findByRole("alert");
    expect(refusal.textContent).toBe("From must be before To.");
    expect(queries(api)).toHaveLength(before);
    for (const label of ["From", "To"]) {
      const input = screen.getByLabelText(label);
      expect(input.getAttribute("aria-invalid")).toBe("true");
      expect(input.getAttribute("aria-describedby")).toBe(refusal.id);
    }
  });
});

describe("empty", () => {
  it("shows how to send traces to a project that has never had a run", async () => {
    renderApp(
      TRACES,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
      }),
    );

    expect(await screen.findByText("No traces yet")).toBeDefined();
    const steps = (await screen.findByText(/LANGSMITH_ENDPOINT/)).textContent;
    expect(steps).toContain("LANGSMITH_TRACING=true");
    expect(steps).toContain(`LANGSMITH_ENDPOINT=${window.location.origin}/langsmith`);
    expect(steps).toContain("LANGSMITH_PROJECT=support-agent");
    expect(steps).toContain(`OTEL_EXPORTER_OTLP_ENDPOINT=${window.location.origin}`);
    expect(steps).toContain("OTEL_EXPORTER_OTLP_HEADERS=Langsmith-Project=support-agent");
    expect(screen.getByText(/LANGSMITH_API_KEY/).textContent).toContain("x-api-key");
  });

  it("encodes the project in the OTLP header, whose values are percent-encoded", async () => {
    renderApp(
      TRACES,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => project(PROJECT_ID, "support agent, eu"),
      }),
    );

    const steps = (await screen.findByText(/LANGSMITH_ENDPOINT/)).textContent;

    expect(steps).toContain("LANGSMITH_PROJECT=support agent, eu");
    expect(steps).toContain("Langsmith-Project=support%20agent%2C%20eu");
  });

  it("wraps the steps at phone width, so no address runs off the screen", async () => {
    renderApp(
      TRACES,
      routes(() => page([]), {
        "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
      }),
    );

    const steps = await screen.findByText(/LANGSMITH_ENDPOINT/);

    expect(steps.className).toContain("wrap-anywhere");
    expect(steps.className).toContain("whitespace-pre-wrap");
    expect(steps.className).not.toContain("overflow-x-auto");
  });

  it("names the latest run and offers a wider range when this one is empty", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([])),
    );

    expect(await screen.findByText("No traces in this range")).toBeDefined();
    expect(screen.getByText(/The latest run started/).querySelector("time")).not.toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Show 30 days" }));

    await waitFor(() => {
      const { from, to } = lastQuery(api)?.time_range ?? { from: "", to: "" };
      expect(Date.parse(to) - Date.parse(from)).toBe(2_592_000_000);
    });
  });

  it("shows 30 d in the range control after Show 30 days from a custom range", async () => {
    const { router } = renderApp(
      `${TRACES}?range=custom&from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z`,
      routes(() => page([])),
    );

    fireEvent.click(await screen.findByRole("button", { name: "Show 30 days" }));

    await waitFor(() => expect(router.state.location.search).toEqual({ range: "30d" }));
    expect(screen.getByLabelText<HTMLSelectElement>("Range").value).toBe("30d");
    expect(screen.queryByLabelText("From")).toBeNull();
  });

  it("shows 30 d after Show 30 days when Custom was picked and applied on 30 days", async () => {
    const { router } = renderApp(
      `${TRACES}?range=30d`,
      routes(() => page([])),
    );
    fireEvent.change(await screen.findByLabelText("Range"), { target: { value: "custom" } });
    fireEvent.change(screen.getByLabelText("From"), { target: { value: "2026-11-01T10:00" } });
    fireEvent.change(screen.getByLabelText("To"), { target: { value: "2026-11-02T10:00" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply range" }));

    fireEvent.click(await screen.findByRole("button", { name: "Show 30 days" }));

    await waitFor(() => expect(router.state.location.search).toEqual({ range: "30d" }));
    expect(screen.getByLabelText<HTMLSelectElement>("Range").value).toBe("30d");
    expect(screen.queryByLabelText("From")).toBeNull();
  });

  it("leaves a Custom that was only being filled in when Show 30 days is pressed", async () => {
    const { router } = renderApp(
      TRACES,
      routes(() => page([])),
    );
    const widen = await screen.findByRole("button", { name: "Show 30 days" });
    fireEvent.change(screen.getByLabelText("Range"), { target: { value: "custom" } });

    fireEvent.click(widen);

    await waitFor(() => expect(router.state.location.search).toEqual({ range: "30d" }));
    expect(screen.getByLabelText<HTMLSelectElement>("Range").value).toBe("30d");
  });

  it("offers no wider range when the range is already 30 days", async () => {
    renderApp(
      `${TRACES}?range=30d`,
      routes(() => page([])),
    );

    expect(await screen.findByText("No traces in this range")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Show 30 days" })).toBeNull();
  });

  it("offers Clear filters when a filter matched nothing", async () => {
    const { api, router } = renderApp(
      `${TRACES}?q=nothing&errors=true`,
      routes(() => page([])),
    );

    expect(await screen.findByText("Nothing matches these filters")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));

    await waitFor(() => expect(lastQuery(api)?.search).toBeNull());
    expect(lastQuery(api)?.filter).toBeNull();
    expect(router.state.location.search).toEqual({});
    expect(screen.getByRole<HTMLInputElement>("searchbox").value).toBe("");
  });
});

describe("loading", () => {
  it("shows the loading state in the frame until the first page arrives", async () => {
    let finish: (value: RunPage) => void = () => {};
    renderApp(
      TRACES,
      routes(
        () =>
          new Promise((resolve) => {
            finish = resolve;
          }),
      ),
    );

    await screen.findByRole("navigation", { name: "Main" });
    expect(await screen.findByText("Loading ...")).toBeDefined();

    finish(page([run()]));
    expect(await table()).toBeDefined();
  });

  it("keeps the rows on screen while a new query runs", async () => {
    const first = run();
    let finish: (value: RunPage) => void = () => {};
    renderApp(
      TRACES,
      routes((request: FakeRequest) =>
        (request.body as RunQuery).filter
          ? new Promise((resolve) => {
              finish = resolve;
            })
          : page([first]),
      ),
    );
    await table();

    fireEvent.click(screen.getByRole("button", { name: "Errors only" }));
    await waitFor(() => expect(finish).not.toBe(undefined));

    expect(screen.getByRole("link", { name: first.name ?? "" })).toBeDefined();
    act(() => finish(page([])));
  });
});

describe("the keyboard's place", () => {
  it("stays on Apply filters, and in the field Enter was pressed in", async () => {
    const { router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));
    const apply = screen.getByRole("button", { name: "Apply filters" });
    const tag = screen.getByLabelText<HTMLInputElement>("Tag");

    fireEvent.change(tag, { target: { value: "beta" } });
    apply.focus();
    fireEvent.click(apply);
    await waitFor(() => expect(router.state.location.search).toEqual({ tag: "beta" }));
    await screen.findByRole("button", { name: "Filters (1)" });
    expect(document.activeElement).toBe(apply);

    fireEvent.change(tag, { target: { value: "gamma" } });
    tag.focus();
    fireEvent.submit(screen.getByRole("form", { name: "Filters" }));
    await waitFor(() => expect(router.state.location.search).toEqual({ tag: "gamma" }));
    expect(document.activeElement).toBe(tag);
  });

  it("shows in the open panel what the URL changes to from elsewhere", async () => {
    const { router } = renderApp(
      `${TRACES}?tag=beta&status=error`,
      routes(() => page([run()])),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Filters (2)" }));

    await act(() => router.history.push(`${TRACES}?tag=gamma&latency_min=2`));

    await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("Tag").value).toBe("gamma"));
    expect(screen.getByLabelText<HTMLSelectElement>("Status").value).toBe("");
    expect(screen.getByLabelText<HTMLInputElement>("Latency at least (s)").value).toBe("2");
  });

  it("keeps what was typed in the panel when the search changes", async () => {
    const { router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Filters" }));
    fireEvent.change(screen.getByLabelText("Tag"), { target: { value: "not applied yet" } });

    fireEvent.change(screen.getByRole("searchbox"), { target: { value: "refund" } });

    await waitFor(() => expect(router.state.location.search).toEqual({ q: "refund" }));
    expect(screen.getByLabelText<HTMLInputElement>("Tag").value).toBe("not applied yet");
  });

  it("goes to the Filters button when Clear filters leaves the panel", async () => {
    renderApp(
      `${TRACES}?tag=beta`,
      routes(() => page([run()])),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Filters (1)" }));
    const clear = screen.getByRole("button", { name: "Clear filters" });
    clear.focus();

    fireEvent.click(clear);

    await waitFor(() => expect(screen.queryByRole("form", { name: "Filters" })).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /^Filters/ }));
  });

  it("goes to the Filters button when Clear filters leaves the empty state", async () => {
    renderApp(
      `${TRACES}?q=nothing`,
      routes((request) => ((request.body as RunQuery).search ? page([]) : page([run()]))),
    );
    const clear = await screen.findByRole("button", { name: "Clear filters" });
    clear.focus();

    fireEvent.click(clear);

    await table();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Filters" }));
  });

  it("goes to the Filters button when Show 30 days leaves the empty state", async () => {
    renderApp(
      TRACES,
      routes((request) => {
        const { from, to } = (request.body as RunQuery).time_range ?? { from: "", to: "" };
        return Date.parse(to) - Date.parse(from) > 86_400_000 ? page([run()]) : page([]);
      }),
    );
    const widen = await screen.findByRole("button", { name: "Show 30 days" });
    widen.focus();

    fireEvent.click(widen);

    await table();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Filters" }));
  });

  it("goes to the table when Refresh goes away", async () => {
    renderApp(TRACES, routes(paged(3)));
    await scrollToEnd();
    const refresh = await screen.findByRole("button", { name: "Refresh" });
    refresh.focus();

    fireEvent.click(refresh);

    await waitFor(() => expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull());
    expect(document.activeElement).toBe(await table());
  });
});

describe("coming back to the list", () => {
  beforeEach(() => useTheClock());
  afterEach(() => vi.useRealTimers());

  const leaveAndComeBack = async (router: ReturnType<typeof renderApp>["router"]) => {
    await act(() => router.history.push(`/w/${WORKSPACE_ID}/settings/general`));
    await screen.findByRole("heading", { name: "Settings" });
    await act(() => vi.advanceTimersByTimeAsync(5300));
    await act(() => router.history.back());
    await screen.findByRole("heading", { name: "Traces" });
    await act(() => vi.advanceTimersByTimeAsync(50));
  };

  it("does not read every loaded page again", async () => {
    const { api, router } = renderApp(TRACES, routes(paged(3)));
    await scrollToEnd();
    await screen.findByRole("button", { name: "Refresh" });
    const before = queries(api).length;

    await leaveAndComeBack(router);

    expect(queries(api)).toHaveLength(before);
    expect(screen.getByRole("button", { name: "Refresh" })).toBeDefined();
  });

  it("does not read them again when the connection returns", async () => {
    const { api } = renderApp(TRACES, routes(paged(3)));
    await scrollToEnd();
    await screen.findByRole("button", { name: "Refresh" });
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = queries(api).length;

    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(50);
    });

    expect(queries(api)).toHaveLength(before);
  });

  it("does not read a page again within 5 seconds", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    const before = queries(api).length;

    await act(() => router.history.push(`/w/${WORKSPACE_ID}/settings/general`));
    await screen.findByRole("heading", { name: "Settings" });
    await act(() => router.history.back());
    await screen.findByRole("heading", { name: "Traces" });
    await act(() => vi.advanceTimersByTimeAsync(50));

    expect(queries(api)).toHaveLength(before);
  });

  it("does not read again when the window gets the focus back", async () => {
    // A custom range does not poll, so the data has gone out of date by then.
    const { api } = renderApp(
      `${TRACES}?range=custom&from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z`,
      routes(paged(1)),
    );
    await table();
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = queries(api).length;

    await act(async () => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      await vi.advanceTimersByTimeAsync(10);
    });
    focusManager.setFocused(undefined);

    expect(queries(api)).toHaveLength(before);
  });

  it("reads a single page again once it is out of date", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    const before = queries(api).length;

    await leaveAndComeBack(router);

    expect(queries(api).length).toBeGreaterThan(before);
  });
});

describe("while another list loads", () => {
  const OTHER_TRACES = `/w/${WORKSPACE_ID}/p/${OTHER_PROJECT_ID}/traces`;
  const slowly = new Promise<RunPage>(() => {});

  it("abandons the read of a list nobody is waiting for", async () => {
    const { api } = renderApp(
      TRACES,
      routes((request) => ((request.body as RunQuery).search ? slowly : page([run()]))),
    );
    await table();
    const sent = vi.spyOn(globalThis, "fetch");
    const box = screen.getByRole("searchbox");

    fireEvent.change(box, { target: { value: "first" } });
    await waitFor(() => expect(lastQuery(api)?.search).toBe("first"));
    fireEvent.change(box, { target: { value: "second" } });
    await waitFor(() => expect(lastQuery(api)?.search).toBe("second"));

    const read = sent.mock.calls.find(([, init]) => String(init?.body).includes('"first"'));
    expect(read?.[1]?.signal?.aborted).toBe(true);
  });

  it("keeps the age of each row, and does not say just now", async () => {
    const item = run({ start_time: new Date(Date.now() - 2 * 3_600_000).toISOString() });
    renderApp(
      TRACES,
      routes((request) => ((request.body as RunQuery).filter ? slowly : page([item]))),
    );
    await screen.findByRole("cell", { name: "2 h ago" });

    fireEvent.click(screen.getByRole("button", { name: "Errors only" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Errors only" }).getAttribute("aria-pressed")).toBe(
        "true",
      ),
    );
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(screen.getByRole("cell", { name: "2 h ago" })).toBeDefined();
    expect(screen.queryByRole("cell", { name: "just now" })).toBeNull();
  });

  it("does not call a list empty before it has answered", async () => {
    const { router } = renderApp(
      `${TRACES}?q=nothing`,
      routes((request) => ((request.body as RunQuery).search ? page([]) : slowly)),
    );
    await screen.findByText("Nothing matches these filters");

    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));

    await waitFor(() => expect(router.state.location.search).toEqual({}));
    expect(await screen.findByText("Loading ...")).toBeDefined();
    expect(screen.queryByText("No traces in this range")).toBeNull();
    expect(screen.queryByText("No traces yet")).toBeNull();
  });

  it("shows nothing of the previous project on the next one", async () => {
    const item = run();
    const { router } = renderApp(
      TRACES,
      routes((request) =>
        (request.body as RunQuery).project_ids?.includes(PROJECT_ID) ? page([item]) : slowly,
      ),
    );
    await screen.findByRole("link", { name: item.name ?? "" });

    await act(() => router.history.push(OTHER_TRACES));

    await waitFor(() => expect(screen.queryByRole("link", { name: item.name ?? "" })).toBeNull());
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.queryByText(/loaded/)).toBeNull();
  });

  it("does not show how to send traces to a project that has not answered", async () => {
    const { api, router } = renderApp(
      TRACES,
      routes(
        (request) =>
          (request.body as RunQuery).project_ids?.includes(PROJECT_ID) ? page([]) : slowly,
        { "GET /projects/{project_id}": () => project(PROJECT_ID, "empty-one") },
      ),
    );
    await screen.findByText("No traces yet");

    await act(() => router.history.push(OTHER_TRACES));

    await waitFor(() =>
      expect(queries(api).some((body) => body.project_ids?.includes(OTHER_PROJECT_ID))).toBe(true),
    );
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(screen.queryByText("No traces yet")).toBeNull();
    expect(screen.getByText("Loading ...")).toBeDefined();
  });

  it("shows nothing of the previous workspace in the next one, even by the same id", async () => {
    const item = run();
    const { router } = renderApp(
      TRACES,
      routes(
        (request) =>
          request.headers.get("x-workspace-id") === WORKSPACE_ID ? page([item]) : slowly,
        {
          "GET /workspaces": () => ({
            items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
          }),
        },
      ),
    );
    await screen.findByRole("link", { name: item.name ?? "" });

    await act(() => router.history.push(`/w/${OTHER_WORKSPACE_ID}/p/${PROJECT_ID}/traces`));

    await waitFor(() => expect(screen.queryByRole("link", { name: item.name ?? "" })).toBeNull());
  });
});

describe("errors", () => {
  it("shows the error with its request id, and retries", async () => {
    let failing = true;
    renderApp(
      TRACES,
      routes(() => (failing ? new ApiFailure(500, "internal", "the read failed") : page([run()]))),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("the read failed");
    expect(alert.textContent).toContain("req-test");

    failing = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));

    expect(await table()).toBeDefined();
  });

  it("waits out a 503 with Retry-After on its own", async () => {
    let calls = 0;
    const { api } = renderApp(
      TRACES,
      routes(() => {
        calls += 1;
        return calls === 1
          ? new ApiFailure(503, "unavailable", "busy", { headers: { "retry-after": "0" } })
          : page([run()]);
      }),
    );

    expect(await table()).toBeDefined();
    expect(queries(api)).toHaveLength(2);
  });

  it("says an operator is needed for a 503 without Retry-After, and does not retry", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => new ApiFailure(503, "unavailable", "no master key")),
    );

    expect(await screen.findByText("An operator is needed")).toBeDefined();
    expect(queries(api)).toHaveLength(1);
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("keeps the rows when a refresh fails, and says they may be stale", async () => {
    const first = run();
    let failing = false;
    const { queryClient } = renderApp(
      TRACES,
      routes(() => (failing ? new ApiFailure(500, "internal", "the read failed") : page([first]))),
    );
    await table();

    failing = true;
    await act(() => queryClient.refetchQueries({ queryKey: [WORKSPACE_ID, "runs"] }));

    expect(await screen.findByText(/may be out of date/)).toBeDefined();
    expect(screen.getByRole("link", { name: first.name ?? "" })).toBeDefined();
  });
});

describe("polling", () => {
  beforeEach(() => useTheClock());
  afterEach(() => vi.useRealTimers());

  it("shows a new run at the next tick", async () => {
    const first = run();
    const second = run();
    let items = [first];
    renderApp(
      TRACES,
      routes(() => page(items)),
    );
    await table();
    expect(screen.queryByRole("link", { name: second.name ?? "" })).toBeNull();

    items = [second, first];
    await pollTick();

    expect(await screen.findByRole("link", { name: second.name ?? "" })).toBeDefined();
  });

  it("keeps the focus on a row link", async () => {
    const item = run();
    renderApp(
      TRACES,
      routes(() => page([item])),
    );
    const link = await screen.findByRole("link", { name: item.name ?? "" });
    link.focus();

    await pollTick();
    await pollTick();

    expect(link.isConnected).toBe(true);
    expect(document.activeElement).toBe(link);
  });

  it("ages the Started column at each tick", async () => {
    const item = run({ start_time: new Date(Date.now() - 50_000).toISOString() });
    renderApp(
      TRACES,
      routes(() => page([item])),
    );
    expect((await screen.findByRole("cell", { name: "just now" })).textContent).toBe("just now");

    await pollTick();
    await pollTick();
    await pollTick();

    expect(await screen.findByRole("cell", { name: "1 min ago" })).toBeDefined();
  });

  it("does not ask for a failed next page again at the next tick", async () => {
    const items = Array.from({ length: 50 }, () => run());
    const { api } = renderApp(
      TRACES,
      routes(async (request) => {
        if (!(request.body as RunQuery).cursor) {
          return page(items, "next");
        }
        // A real network takes a moment, which is what lets the table see it loading.
        await new Promise((resolve) => setTimeout(resolve, 5));
        return new ApiFailure(500, "internal", "the read failed");
      }),
    );
    await scrollToEnd();
    await screen.findByText(/may be out of date/);

    await pollTick();
    await pollTick();
    await pollTick();

    expect(queries(api).filter((body) => body.cursor === "next")).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Try again" })).toBeDefined();
  });

  it("offers Refresh while a next page has failed, and a poll cannot end that", async () => {
    const items = Array.from({ length: 50 }, () => run());
    const { api } = renderApp(
      TRACES,
      routes(async (request) => {
        if (!(request.body as RunQuery).cursor) {
          return page(items, "next");
        }
        await new Promise((resolve) => setTimeout(resolve, 5));
        return new ApiFailure(503, "unavailable", "no master key");
      }),
    );
    await scrollToEnd();
    await screen.findByText(/may be out of date/);
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    const before = queries(api).length;

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));

    await waitFor(() => expect(queries(api).length).toBeGreaterThan(before));
    expect(lastQuery(api)?.cursor).toBeNull();
    await waitFor(() => expect(screen.queryByText(/may be out of date/)).toBeNull());
    await pollTick();
    expect(queries(api).length).toBeGreaterThan(before + 1);
  });

  it("goes on in a tall window until the reader scrolls", async () => {
    removeSize();
    removeSize = giveElementsASize(1000, 1600);
    const { api } = renderApp(TRACES, routes(paged(3)));
    await table();

    await pollTick();
    await pollTick();

    expect(queries(api).map((body) => body.cursor)).toEqual([null, null, null]);
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });

  it("ages a row by when it was read, not by the next render", async () => {
    const item = run({ start_time: new Date(Date.now() - 30_000).toISOString() });
    renderApp(
      `${TRACES}?range=custom&from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z`,
      routes(() => page([item])),
    );
    await screen.findByRole("cell", { name: "just now" });

    await act(() => vi.advanceTimersByTimeAsync(120_000));
    fireEvent.click(screen.getByRole("button", { name: "Filters" }));

    expect(screen.getByRole("cell", { name: "just now" })).toBeDefined();
  });

  it("does not poll a custom range, which cannot gain new runs", async () => {
    const { api } = renderApp(
      `${TRACES}?range=custom&from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z`,
      routes(() => page([run()])),
    );
    await table();
    const before = queries(api).length;

    await pollTick();
    await pollTick();

    expect(queries(api)).toHaveLength(before);
  });

  it("holds the rows still while Select is on, and Refresh takes over", async () => {
    const item = run();
    const { api } = renderApp(
      TRACES,
      routes(() => page([item])),
    );
    await table();
    fireEvent.click(screen.getByRole("button", { name: "Select" }));
    const loaded = queries(api).length;

    await pollTick();
    await pollTick();
    expect(queries(api)).toHaveLength(loaded);

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(queries(api).length).toBeGreaterThan(loaded));

    fireEvent.click(screen.getByRole("button", { name: "Select" }));
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
    const held = queries(api).length;
    await pollTick();
    expect(queries(api).length).toBeGreaterThan(held);
  });

  it("holds the rows still when the connection returns while Select is on", async () => {
    const { api } = renderApp(
      TRACES,
      routes(() => page([run()])),
    );
    await table();
    fireEvent.click(screen.getByRole("button", { name: "Select" }));
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = queries(api).length;

    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(50);
    });

    expect(queries(api)).toHaveLength(before);
  });

  it("does not offer Refresh under Select on a custom range, which never polled", async () => {
    const item = run();
    renderApp(
      `${TRACES}?range=custom&from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z`,
      routes(() => page([item])),
    );
    await table();

    fireEvent.click(screen.getByRole("button", { name: "Select" }));

    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });

  it("stops once a second page is in, and Refresh starts it again", async () => {
    const { api } = renderApp(TRACES, routes(paged(3)));
    await scrollToEnd();
    const refresh = await screen.findByRole("button", { name: "Refresh" });
    const loaded = queries(api).length;

    await pollTick();
    await pollTick();
    expect(queries(api)).toHaveLength(loaded);

    fireEvent.click(refresh);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull());
    const refreshed = queries(api).length;

    await pollTick();

    expect(queries(api).length).toBeGreaterThan(refreshed);
    expect(lastQuery(api)?.cursor).toBeNull();
  });
});

describe("large data", () => {
  it("keeps one page in the query window, and loads more on scroll", async () => {
    const { api } = renderApp(TRACES, routes(paged(3)));

    await table();
    const first = queries(api)[0];
    await scrollToEnd();
    await waitFor(() => expect(queries(api).length).toBeGreaterThanOrEqual(2));

    const second = queries(api)[1];
    expect(second?.cursor).toBe("1");
    expect(second?.time_range).toEqual(first?.time_range);
  });

  it("stops asking when a next page fails, until asked to try again", async () => {
    const items = Array.from({ length: 50 }, () => run());
    let failing = true;
    const { api } = renderApp(
      TRACES,
      routes(async (request) => {
        if (!(request.body as RunQuery).cursor) {
          return page(items, "next");
        }
        // A real network takes a moment, which is what lets the table see it loading.
        await new Promise((resolve) => setTimeout(resolve, 5));
        return failing ? new ApiFailure(500, "internal", "the read failed") : page([run()]);
      }),
    );
    await table();
    await scrollToEnd();
    const nextPages = () => queries(api).filter((body) => body.cursor === "next");

    await screen.findByText(/may be out of date/);
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(nextPages()).toHaveLength(1);
    expect(screen.getByText(/loaded/).textContent).toBe("50 loaded, more to load");

    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await waitFor(() => expect(screen.getByText(/loaded/).textContent).toBe("51 loaded"));
    expect(nextPages()).toHaveLength(2);
    expect(queries(api).filter((body) => body.cursor === null)).toHaveLength(1);
  });

  it("renders only the rows in view", async () => {
    renderApp(TRACES, routes(paged(1)));

    await table();

    // Header row plus the ten that fit in 440 px, plus overscan.
    expect(screen.getAllByRole("row").length).toBeLessThan(30);
    expect(screen.getByText(/loaded/).textContent).toBe("50 loaded");
  });

  it("offers Refresh once a second page is in, back to a fresh first page", async () => {
    const { api } = renderApp(TRACES, routes(paged(3)));
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
    await table();
    await scrollToEnd();

    const refresh = await screen.findByRole("button", { name: "Refresh" });
    const before = queries(api).length;
    fireEvent.click(refresh);

    await waitFor(() => expect(queries(api).length).toBeGreaterThan(before));
    expect(queries(api)[before]?.cursor).toBeNull();
    await waitFor(() => expect(screen.getByText(/loaded/).textContent).toContain("50 loaded"));
    expect(((await table()).parentElement as HTMLElement).scrollTop).toBe(0);
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });
});
