import { onlineManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import { PROJECT_ID, WORKSPACE_ID, project, workspace } from "../../test/fixtures.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";
import { parseThreadsSearch } from "./search.ts";

type ThreadQuery = components["schemas"]["ThreadQuery"];
type ThreadPage = components["schemas"]["ThreadPage"];
type ThreadSummary = components["schemas"]["ThreadSummary"];

const THREADS = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/threads`;

let nextThread = 0;

function thread(fields: Partial<ThreadSummary> = {}): ThreadSummary {
  nextThread += 1;
  return {
    thread_id: `thread-${nextThread}`,
    project_id: PROJECT_ID,
    turn_count: 3,
    rootless_turn_count: 0,
    error_count: 0,
    rootless_error_turn_count: 0,
    first_start_time: "2026-11-07T11:50:00.000000Z",
    last_start_time: "2026-11-07T11:58:00.000000Z",
    last_end_time: "2026-11-07T11:58:03.100000Z",
    total_tokens: 2874,
    total_cost: 0.0018,
    first_inputs_preview: `{"question":"refund for order ${nextThread}"}`,
    last_outputs_preview: '{"answer":"done"}',
    ...fields,
  };
}

const page = (items: ThreadSummary[], next_cursor: string | null = null): ThreadPage => ({
  items,
  next_cursor,
});

type QueryRoute = NonNullable<FakeRoutes["POST /projects/{project_id}/threads/query"]>;

const routes = (query: QueryRoute, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "POST /projects/{project_id}/threads/query": query,
    ...extra,
  }) satisfies FakeRoutes;

const queries = (api: ReturnType<typeof renderApp>["api"]) =>
  api
    .requestsTo("POST /projects/{project_id}/threads/query")
    .map((request) => request.body as ThreadQuery);

const lastQuery = (api: ReturnType<typeof renderApp>["api"]) => queries(api).at(-1);

const table = () => screen.findByRole("table", { name: "Threads" });

const paged = (pages: number): QueryRoute => {
  const items = Array.from({ length: pages }, () => Array.from({ length: 50 }, () => thread()));
  return (request) => {
    const at = Number((request.body as ThreadQuery).cursor ?? 0);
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

describe("the list", () => {
  it("reads this project's threads over the last 24 hours, without a search", async () => {
    const before = Date.now();
    const { api } = renderApp(
      THREADS,
      routes(() => page([thread()])),
    );
    await table();

    const request = api.requestsTo("POST /projects/{project_id}/threads/query")[0];
    expect(request?.path).toBe(`/projects/${PROJECT_ID}/threads/query`);
    expect(request?.headers.get("x-workspace-id")).toBe(WORKSPACE_ID);
    const body = request?.body as ThreadQuery;
    expect(body.search).toBeNull();
    expect(body.limit).toBe(50);
    expect(body.cursor).toBeNull();
    const from = Date.parse(body.time_range.from);
    const to = Date.parse(body.time_range.to);
    expect(to).toBeGreaterThanOrEqual(before);
    expect(to - from).toBe(86_400_000);
  });

  it("reads rootless turns apart from root turns, never added in", async () => {
    renderApp(
      THREADS,
      routes(() =>
        page([
          thread({
            turn_count: 5,
            rootless_turn_count: 2,
            error_count: 1,
            rootless_error_turn_count: 1,
          }),
        ]),
      ),
    );
    const row = within(await table()).getAllByRole("row")[1] as HTMLElement;
    const cells = within(row).getAllByRole("cell");

    expect(cells[1]?.textContent).toBe("5 2 rootless");
    expect(
      within(cells[1] as HTMLElement)
        .getByText("2 rootless")
        .className.split(" "),
    ).toContain("text-muted");
    expect(cells[2]?.textContent).toBe("1 1 rootless");
    expect(
      within(cells[2] as HTMLElement)
        .getByText("1 rootless")
        .className.split(" "),
    ).toContain("text-accent");
  });

  it("shows no rootless word for a thread with none", async () => {
    renderApp(
      THREADS,
      routes(() => page([thread({ error_count: 2 })])),
    );
    const row = within(await table()).getAllByRole("row")[1] as HTMLElement;

    expect(row.textContent).not.toMatch(/rootless/);
  });

  it("explains that a thread is a set of traces", async () => {
    renderApp(
      THREADS,
      routes(() => page([])),
    );

    expect(await screen.findByText(/A thread is a set of traces with the same/)).toBeDefined();
  });

  it("shows each thread's first input, turns, errors, last active, tokens and cost", async () => {
    vi.spyOn(Date, "now").mockReturnValue(Date.parse("2026-11-07T12:00:00.000Z"));
    renderApp(
      THREADS,
      routes(() => page([thread({ turn_count: 1234, error_count: 2 })])),
    );
    const row = within(await table()).getAllByRole("row")[1] as HTMLElement;
    const cells = within(row).getAllByRole("cell");
    expect(cells[0]?.textContent).toMatch(/refund for order/);
    // A preview is a payload, so it is in the mono face at the label size.
    expect(cells[0]?.querySelector("a span")?.className).toContain("font-mono");
    expect(cells[0]?.querySelector("a span")?.className).toContain("text-label");
    expect(cells[1]?.textContent).toBe("1,234");
    expect(cells[2]?.textContent).toBe("2");
    expect(cells[3]?.textContent).toBe("2 min ago");
    expect(cells[4]?.textContent).toBe("2,874");
    expect(cells[5]?.textContent).toBe("$0.0018");
    // More than none is what needs a look.
    expect(cells[2]?.querySelector(".text-accent")).not.toBeNull();
    expect(
      within(await table())
        .getAllByRole("columnheader")
        .map((head) => head.textContent),
    ).toEqual(["First input", "Turns", "Errors", "Last active", "Tokens", "Cost"]);
  });

  it("links a row to its thread, with an id that is free text encoded", async () => {
    const id = "a/b c%d?e#f";
    renderApp(
      THREADS,
      routes(() => page([thread({ thread_id: id })])),
    );
    const link = within(await table()).getByRole("link");
    expect(link.getAttribute("href")).toBe(`${THREADS}/${"a%2Fb%20c%25d%3Fe%23f"}`);
  });

  it("names a row's link shortly, and tells rows with the same first input apart", async () => {
    const long = "x".repeat(2048);
    renderApp(
      THREADS,
      routes(() =>
        page([
          thread({ thread_id: "a", first_inputs_preview: '{"q":"hello"}' }),
          thread({ thread_id: "b", first_inputs_preview: '{"q":"hello"}' }),
          thread({ thread_id: "c", first_inputs_preview: null }),
          thread({ thread_id: "d", first_inputs_preview: long }),
        ]),
      ),
    );
    await table();
    const links = () => within(screen.getByRole("table", { name: "Threads" })).getAllByRole("link");
    await waitFor(() => expect(links()).toHaveLength(4));
    const names = links().map((link) => link.getAttribute("aria-label"));
    expect(names.slice(0, 3)).toEqual([
      '{"q":"hello"}, thread a',
      '{"q":"hello"}, thread b',
      "no input preview, thread c",
    ]);
    expect(names[3]).toBe(`${"x".repeat(80)}..., thread d`);
    // The whole preview stays for a reader who can hover, but is not read out on the link.
    const cutLink = links()[3] as HTMLElement;
    expect(cutLink.hasAttribute("title")).toBe(false);
    expect((cutLink.firstElementChild as HTMLElement).title).toBe(long);
    expect((cutLink.firstElementChild as HTMLElement).className).toContain("relative");
  });

  it("reads a missing cost and tokens as unknown, never 0", async () => {
    const missing: ThreadSummary = {
      ...thread(),
      total_tokens: null,
      total_cost: null,
      first_inputs_preview: null,
    };
    renderApp(
      THREADS,
      routes(() => page([missing])),
    );
    const cells = within(within(await table()).getAllByRole("row")[1] as HTMLElement).getAllByRole(
      "cell",
    );
    expect(cells[0]?.textContent).toBe("no input preview");
    expect(within(cells[0] as HTMLElement).getByText("no input preview").className).toContain(
      "font-sans",
    );
    expect(cells[4]?.textContent).toBe("-");
    expect(cells[5]?.textContent).toBe("-");
  });

  it("shows no accent for a thread with no errors", async () => {
    renderApp(
      THREADS,
      routes(() => page([thread()])),
    );
    const main = await table();
    expect(main.querySelector(".text-accent")).toBeNull();
  });

  it("offers no sort: the contract has none", async () => {
    renderApp(
      THREADS,
      routes(() => page([thread()])),
    );
    expect(within(await table()).queryByRole("button")).toBeNull();
  });

  it("counts what is loaded and never claims a total", async () => {
    renderApp(
      THREADS,
      routes(() => page([thread(), thread()])),
    );
    await table();
    expect(document.querySelector("main output")?.textContent).toBe("2 loaded");
  });
});

describe("search and time", () => {
  it("sends the search box to the query, and starts again from the first page", async () => {
    const { api, router } = renderApp(
      THREADS,
      routes(() => page([thread()])),
    );
    await table();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search threads" }), {
      target: { value: "refund" },
    });
    await waitFor(() => expect(lastQuery(api)?.search).toBe("refund"));
    expect(lastQuery(api)?.cursor).toBeNull();
    await waitFor(() => expect(router.state.location.search).toEqual({ q: "refund" }));
  });

  it("applies a range from the URL, and keeps a preset out of a default link", async () => {
    const { api, router } = renderApp(
      `${THREADS}?range=7d`,
      routes(() => page([thread()])),
    );
    await table();
    const query = queries(api)[0] as ThreadQuery;
    expect(Date.parse(query.time_range.to) - Date.parse(query.time_range.from)).toBe(604_800_000);
    expect(router.state.location.search).toEqual({ range: "7d" });
    fireEvent.change(screen.getByRole("combobox", { name: "Range" }), {
      target: { value: "24h" },
    });
    await waitFor(() => expect(router.state.location.search).toEqual({}));
  });

  it("drops what a hand-edited URL holds that the page does not read", async () => {
    const { api } = renderApp(
      `${THREADS}?errors=true&range=forever&from=x&q=+`,
      routes(() => page([thread()])),
    );
    await table();
    const query = queries(api)[0] as ThreadQuery;
    expect(query.search).toBeNull();
    expect(Date.parse(query.time_range.to) - Date.parse(query.time_range.from)).toBe(86_400_000);
  });

  it("keeps the rows on screen while a new search is on its way", async () => {
    let answer: (value: ThreadPage) => void = () => {};
    const first = thread();
    const { api } = renderApp(
      THREADS,
      routes((request) =>
        (request.body as ThreadQuery).search
          ? new Promise<ThreadPage>((resolve) => {
              answer = resolve;
            })
          : page([first]),
      ),
    );
    await table();
    fireEvent.change(screen.getByRole("searchbox", { name: "Search threads" }), {
      target: { value: "zzz" },
    });
    await waitFor(() => expect(lastQuery(api)?.search).toBe("zzz"));
    expect(screen.getByText(first.first_inputs_preview as string)).toBeTruthy();
    expect(screen.queryByText("Loading ...")).toBeNull();
    await act(async () => {
      answer(page([]));
    });
  });

  it("waits for the answer before saying a new search found nothing", async () => {
    let answer: (value: ThreadPage) => void = () => {};
    const { api } = renderApp(
      THREADS,
      routes((request) =>
        (request.body as ThreadQuery).search
          ? new Promise<ThreadPage>((resolve) => {
              answer = resolve;
            })
          : page([]),
      ),
    );
    await screen.findByText("No threads in this range");
    fireEvent.change(screen.getByRole("searchbox", { name: "Search threads" }), {
      target: { value: "zzz" },
    });
    await waitFor(() => expect(lastQuery(api)?.search).toBe("zzz"));
    await screen.findByText("Loading ...");
    expect(screen.queryByText("No threads in this range")).toBeNull();
    expect(screen.queryByText("Nothing matches this search")).toBeNull();
    await act(async () => {
      answer(page([]));
    });
    await screen.findByText("Nothing matches this search");
  });

  it("does not show another project's rows while its own are on their way", async () => {
    const other = "00000000-0000-4000-8000-0000000000a2";
    let answer: (value: ThreadPage) => void = () => {};
    const first = thread();
    const { router } = renderApp(
      THREADS,
      routes((request) =>
        request.path.includes(other)
          ? new Promise<ThreadPage>((resolve) => {
              answer = resolve;
            })
          : page([first]),
      ),
    );
    await table();
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/p/$projectId/threads",
        params: { workspaceId: WORKSPACE_ID, projectId: other },
      }),
    );
    await screen.findByText("Loading ...");
    expect(screen.queryByText(first.first_inputs_preview as string)).toBeNull();
    await act(async () => {
      answer(page([]));
    });
  });
});

describe("states", () => {
  it("shows Loading while the first read is on its way", async () => {
    renderApp(
      THREADS,
      routes(() => new Promise<ThreadPage>(() => {})),
    );
    await screen.findByRole("heading", { level: 1, name: "Threads" });
    expect(await screen.findByText("Loading ...")).toBeTruthy();
    expect(document.querySelector("main output")?.textContent).toBe("");
  });

  it("explains what makes a thread when there are none in the range", async () => {
    renderApp(
      THREADS,
      routes(() => page([])),
    );
    await screen.findByText("No threads in this range");
    const main = document.querySelector("main") as HTMLElement;
    for (const key of [
      "thread_id",
      "session_id",
      "conversation_id",
      "session.id",
      "gen_ai.conversation.id",
    ]) {
      expect(within(main).getByText(key).tagName).toBe("CODE");
    }
    expect(screen.queryByRole("button", { name: "Clear search" })).toBeNull();
  });

  it("offers Clear search when a search matched nothing, and keeps the keyboard's place", async () => {
    const { router, api } = renderApp(
      `${THREADS}?q=nothing`,
      routes((request) => ((request.body as ThreadQuery).search ? page([]) : page([thread()]))),
    );
    await screen.findByText("Nothing matches this search");
    screen.getByRole("button", { name: "Clear search" }).click();
    await table();
    expect(router.state.location.search).toEqual({});
    expect(lastQuery(api)?.search).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("searchbox", { name: "Search threads" }));
  });

  it("shows the server's failure in place of the rows, with a request id and retry", async () => {
    let calls = 0;
    renderApp(
      THREADS,
      routes(() => {
        calls += 1;
        return calls === 1
          ? new ApiFailure(500, "internal", "storage read failed")
          : page([thread()]);
      }),
    );
    await screen.findByText("Something went wrong in orrery");
    expect(screen.getByText("req-test")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await table();
  });

  it("hands the keyboard to the title when the first read's Try again succeeds", async () => {
    let failing = true;
    renderApp(
      THREADS,
      routes(() =>
        failing ? new ApiFailure(500, "internal", "storage read failed") : page([thread()]),
      ),
    );
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await table();
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1, name: "Threads" }));
  });

  it("says a missing project is not in this workspace, with no count", async () => {
    renderApp(
      THREADS,
      routes(() => new ApiFailure(404, "not_found", "project not found")),
    );
    await screen.findByText("Not found in this workspace");
    expect(document.querySelector("main output")?.textContent).toBe("");
    expect(screen.queryByText("No threads in this range")).toBeNull();
  });

  it("explains a server that wants a wait after its retries run out", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderApp(
      THREADS,
      routes(
        () =>
          new ApiFailure(429, "rate_limited", "slow down", {
            headers: { "retry-after": "1" },
          }),
      ),
    );
    await act(() => vi.advanceTimersByTimeAsync(4000));
    expect(await screen.findByText("orrery is busy")).toBeTruthy();
  });

  it("does not poll: a read answered once stays until Refresh", async () => {
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    const { api } = renderApp(
      THREADS,
      routes(() => page([thread()])),
    );
    await table();
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    expect(queries(api)).toHaveLength(1);
  });

  it("derives no finished word from a thread's last end", async () => {
    renderApp(
      THREADS,
      routes(() => page([thread({ last_end_time: "2026-11-07T11:58:03.100000Z" })])),
    );
    await table();
    expect(document.querySelector("main")?.textContent).not.toMatch(/finished|completed|done\b/i);
  });
});

describe("large data", () => {
  it("renders only the rows in view of a long list", async () => {
    renderApp(THREADS, routes(paged(4)));
    const rows = within(await table()).getAllByRole("row");
    expect(rows.length).toBeLessThan(60);
  });

  it("reads the next page by cursor when scrolled near the end, on the same window", async () => {
    const { api } = renderApp(THREADS, routes(paged(2)));
    await table();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("50 loaded, more to load"),
    );
    await scrollToEnd();
    await waitFor(() => expect(queries(api)).toHaveLength(2));
    const [first, second] = queries(api) as [ThreadQuery, ThreadQuery];
    expect(second.cursor).toBe("1");
    expect(second.time_range).toEqual(first.time_range);
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("100 loaded"),
    );
  });

  it("shows a thread twice only once when it moved between pages", async () => {
    const repeated = thread();
    renderApp(
      THREADS,
      routes((request) =>
        (request.body as ThreadQuery).cursor
          ? page([repeated, thread()])
          : page([repeated, ...Array.from({ length: 49 }, () => thread())], "1"),
      ),
    );
    await table();
    await scrollToEnd();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("51 loaded"),
    );
  });

  it("keeps the rows and a retry when the next page fails, and asks nothing by itself", async () => {
    const items = Array.from({ length: 50 }, () => thread());
    let failing = true;
    const { api } = renderApp(
      THREADS,
      routes((request) => {
        if (!(request.body as ThreadQuery).cursor) {
          return page(items, "1");
        }
        // A reply that takes a moment, so loadingMore is seen to go up and come back down.
        return failing
          ? new Promise<ApiFailure>((resolve) => {
              setTimeout(() => resolve(new ApiFailure(500, "internal", "page failed")), 30);
            })
          : page([thread()]);
      }),
    );
    await table();
    await scrollToEnd();
    await waitFor(() => expect(queries(api)).toHaveLength(2));
    await screen.findByText(/What is shown may be out of date/);
    // Rows stay on screen.
    expect(within(await table()).getAllByRole("row").length).toBeGreaterThan(5);

    await act(() => new Promise((resolve) => setTimeout(resolve, 300)));
    expect(queries(api)).toHaveLength(2);
    failing = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("51 loaded"),
    );
    // Try again read the page that failed, and nothing else.
    expect(queries(api)).toHaveLength(3);
    expect(queries(api)[2]?.cursor).toBe("1");
  });

  it("hands the keyboard to the table when a failed page's retry goes away", async () => {
    let failing = true;
    const items = Array.from({ length: 50 }, () => thread());
    renderApp(
      THREADS,
      routes((request) => {
        if (!(request.body as ThreadQuery).cursor) {
          return page(items, "1");
        }
        return failing ? new ApiFailure(500, "internal", "page failed") : page([thread()]);
      }),
    );
    await table();
    await scrollToEnd();
    const retry = await screen.findByRole("button", { name: "Try again" });
    retry.focus();
    failing = false;
    fireEvent.click(retry);
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("51 loaded"),
    );
    expect(document.activeElement).toBe(await table());
  });

  it("Refresh goes back to one fresh page, and moves the focus to the table", async () => {
    const { api } = renderApp(THREADS, routes(paged(2)));
    await table();
    await scrollToEnd();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("100 loaded"),
    );
    const before = queries(api).length;
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(queries(api).length).toBe(before + 1));
    expect(queries(api).at(-1)?.cursor).toBeNull();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("50 loaded, more to load"),
    );
    expect(document.activeElement).toBe(await table());
  });
});

describe("a long list on return", () => {
  const useTheClock = () =>
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });

  const loadTwoPages = async (api: ReturnType<typeof renderApp>["api"]) => {
    await table();
    await scrollToEnd();
    await waitFor(() => expect(queries(api)).toHaveLength(2));
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("100 loaded"),
    );
  };

  it("does not read every loaded page again when the page comes back", async () => {
    useTheClock();
    const { api, router } = renderApp(THREADS, routes(paged(2)));
    await loadTwoPages(api);
    const before = queries(api).length;
    await act(() => router.history.push(`/w/${WORKSPACE_ID}/settings/general`));
    await screen.findByRole("heading", { name: "Settings" });
    await act(() => vi.advanceTimersByTimeAsync(5300));
    await act(() => router.history.back());
    await screen.findByRole("heading", { level: 1, name: "Threads" });
    await act(() => vi.advanceTimersByTimeAsync(50));
    expect(queries(api)).toHaveLength(before);
  });

  it("does not read every loaded page again when the connection returns", async () => {
    useTheClock();
    const { api } = renderApp(THREADS, routes(paged(2)));
    await loadTwoPages(api);
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = queries(api).length;
    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(queries(api)).toHaveLength(before);
  });
});

describe("search params", () => {
  it("keeps a preset range, and leaves the default out", () => {
    expect(parseThreadsSearch({ range: "7d" })).toMatchObject({ range: "7d" });
    expect(parseThreadsSearch({ range: "24h" }).range).toBeUndefined();
  });

  it("keeps the from and to of a custom range only", () => {
    expect(parseThreadsSearch({ range: "7d", from: "a", to: "b" })).toEqual({
      q: undefined,
      range: "7d",
      from: undefined,
      to: undefined,
    });
    expect(parseThreadsSearch({ range: "custom", from: "a", to: "b" })).toMatchObject({
      range: "custom",
      from: "a",
      to: "b",
    });
  });
});
