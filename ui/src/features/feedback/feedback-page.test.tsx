import { onlineManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes, RawBody } from "../../test/fake-api.ts";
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
import { decodeFeedback } from "../../workers/decode.ts";
import { parseFeedbackSearch } from "./search.ts";

vi.mock("../../workers/decode.ts", { spy: true });

type Feedback = components["schemas"]["Feedback"];
type FeedbackConfig = components["schemas"]["FeedbackConfig"];
type FeedbackPage = components["schemas"]["FeedbackPage"];
type ProjectStats = components["schemas"]["ProjectStats"];
type FeedbackRoute = NonNullable<FakeRoutes["GET /feedback"]>;

const FEEDBACK = `/w/${WORKSPACE_ID}/p/${PROJECT_ID}/feedback`;
const RUN = "00000000-0000-4000-8000-0000000000e1";
const TRACE = "00000000-0000-4000-8000-0000000000c1";
const EVALUATOR_RUN = "00000000-0000-4000-8000-0000000000e9";

let nextEntry = 0;

function entry(fields: Partial<Feedback> = {}): Feedback {
  nextEntry += 1;
  return {
    id: `00000000-0000-4000-8000-f${String(nextEntry).padStart(11, "0")}`,
    target: "run",
    run_id: RUN,
    trace_id: TRACE,
    project_id: PROJECT_ID,
    key: "correctness",
    score: 0.5,
    comment: "states a policy the agent never received",
    source_type: "app",
    created_at: "2026-11-07T11:59:00.000000Z",
    modified_at: "2026-11-07T11:59:00.000000Z",
    ...fields,
  };
}

const page = (items: Feedback[], next_cursor: string | null = null): FeedbackPage => ({
  items,
  next_cursor,
});

const config = (feedback_key: string, body: FeedbackConfig["config"]): FeedbackConfig => ({
  feedback_key,
  config: body,
  is_lower_score_better: false,
  created_at: "2026-11-01T00:00:00.000000Z",
  modified_at: "2026-11-01T00:00:00.000000Z",
});

const stats = (keys: string[], projectKeys: string[] = []): ProjectStats => ({
  project_id: PROJECT_ID,
  from: "2026-10-08T00:00:00Z",
  to: "2026-11-08T00:00:00Z",
  interval: "1d",
  totals: {
    start: "2026-10-08T00:00:00Z",
    run_count: 0,
    error_count: 0,
    rootless_trace_count: 0,
    rootless_error_trace_count: 0,
    prompt_tokens: 0,
  },
  buckets: [],
  feedback_stats: Object.fromEntries(keys.map((key) => [key, { n: 1 }])),
  project_feedback_stats: Object.fromEntries(projectKeys.map((key) => [key, { n: 1 }])),
});

const routes = (list: FeedbackRoute, extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({
      items: [project(), project(OTHER_PROJECT_ID, "other")],
      next_cursor: null,
    }),
    "GET /projects/{project_id}": () => project(PROJECT_ID, "support-agent"),
    "GET /projects/{project_id}/stats": () => stats([]),
    "GET /feedback": list,
    "GET /feedback-configs": () => ({ items: [] }),
    "GET /feedback/{feedback_id}": () => new ApiFailure(404, "not_found", "No entry."),
    ...extra,
  }) satisfies FakeRoutes;

/** A list whose entries the single-entry read also answers. */
const serving = (items: Feedback[], extra: FakeRoutes = {}) =>
  routes(() => page(items), {
    "GET /feedback/{feedback_id}": (request) =>
      items.find((item) => item.id === request.path.split("/").at(-1)) ??
      new ApiFailure(404, "not_found", "No entry."),
    ...extra,
  });

const table = () => screen.findByRole("table", { name: "Feedback" });

const openEntry = async (name: RegExp | string = /^Open /) => {
  const buttons = within(await table()).getAllByRole("button", { name });
  fireEvent.click(buttons[0] as HTMLElement);
  return screen.findByRole("complementary", { name: "Feedback entry" });
};

const listQueries = (api: ReturnType<typeof renderApp>["api"]) =>
  api.requestsTo("GET /feedback").map((request) => request.query);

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
  it("reads this project's feedback, newest first, 50 at a time", async () => {
    const { api } = renderApp(FEEDBACK, serving([entry()]));
    await table();
    const query = listQueries(api)[0];
    expect(query?.get("project_id")).toBe(PROJECT_ID);
    expect(query?.get("limit")).toBe("50");
    expect(query?.has("key")).toBe(false);
    expect(query?.has("source_type")).toBe(false);
  });

  it("shows key, score, value, comment, source, target and time", async () => {
    renderApp(
      FEEDBACK,
      serving([entry({ value: "polite", source_type: "model", key: "tone", score: 1 })]),
    );
    const rows = within(await table()).getAllByRole("row");
    const cells = within(rows[1] as HTMLElement).getAllByRole("cell");
    expect(cells.map((cell) => cell.textContent)).toEqual([
      "tone",
      "1",
      "polite",
      "states a policy the agent never received",
      "model",
      "run 00000000",
      expect.stringContaining("ago"),
    ]);
  });

  it("reads a missing score as unknown, never 0", async () => {
    renderApp(FEEDBACK, serving([entry({ score: null, value: undefined, comment: null })]));
    const rows = within(await table()).getAllByRole("row");
    const cells = within(rows[1] as HTMLElement).getAllByRole("cell");
    expect(cells[1]?.textContent).toBe("-");
    expect(cells[2]?.textContent).toBe("-");
    expect(cells[3]?.textContent).toBe("-");
  });

  it("reads an error entry in accent, and a clean one without", async () => {
    renderApp(
      FEEDBACK,
      serving([entry({ key: "failed", is_error: true }), entry({ key: "clean" })]),
    );
    const failed = within(await table()).getByRole("button", { name: /Open failed/ });
    const clean = within(await table()).getByRole("button", { name: /Open clean/ });
    expect(failed.className).toContain("text-accent");
    expect(clean.className).not.toContain("text-accent");
  });

  it("reads a score of 0 or false as what it is, never as missing", async () => {
    renderApp(FEEDBACK, serving([entry({ score: 0 }), entry({ score: false })]));
    const rows = within(await table()).getAllByRole("row");
    expect(within(rows[1] as HTMLElement).getAllByRole("cell")[1]?.textContent).toBe("0");
    expect(within(rows[2] as HTMLElement).getAllByRole("cell")[1]?.textContent).toBe("false");
  });

  it("says an error entry in a word, and in the name of its button", async () => {
    renderApp(
      FEEDBACK,
      serving([entry({ key: "failed", is_error: true }), entry({ key: "clean" })]),
    );
    const failed = within(await table()).getByRole("button", {
      name: "Open failed, app, error",
    });
    expect(failed.textContent).toBe("failederror");
    const clean = within(await table()).getByRole("button", { name: "Open clean, app" });
    expect(clean.textContent).toBe("clean");
  });

  it("gives a cut score and value their full text as a tooltip", async () => {
    const value = "x".repeat(90);
    renderApp(FEEDBACK, serving([entry({ score: 0.8333333333333334, value })]));
    const cells = within(within(await table()).getAllByRole("row")[1] as HTMLElement).getAllByRole(
      "cell",
    );
    expect(within(cells[1] as HTMLElement).getByTitle("0.8333333333333334")).toBeTruthy();
    expect(within(cells[2] as HTMLElement).getByTitle(value)).toBeTruthy();
  });

  it("collapses value JSON in the table", async () => {
    renderApp(FEEDBACK, serving([entry({ value: { a: 1, b: 2 } }), entry({ value: [1] })]));
    const main = await table();
    expect(main.textContent).toContain("{2 keys}");
    expect(main.textContent).toContain("[1 item]");
    expect(main.textContent).not.toContain('"a"');
  });

  it("keeps the count of what is loaded in a live region, and claims no total", async () => {
    renderApp(FEEDBACK, serving([entry()]));
    await table();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("1 loaded"),
    );
  });
});

describe("the target of an entry", () => {
  it("links a run to its step in its trace, reading nothing about it", async () => {
    const { api } = renderApp(FEEDBACK, serving([entry()]));
    const link = within(await table()).getByRole("link", { name: "run 00000000" });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/traces/${TRACE}?step=${RUN}`);
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(0);
  });

  it("shows a run without a known trace as its id, with no link", async () => {
    renderApp(FEEDBACK, serving([entry({ trace_id: null })]));
    const main = await table();
    expect(main.textContent).toContain("run 00000000");
    expect(within(main).queryByRole("link")).toBeNull();
  });

  it("links a thread by its free-text id, encoded", async () => {
    renderApp(
      FEEDBACK,
      serving([entry({ target: "thread", run_id: null, trace_id: null, thread_id: "a b/c" })]),
    );
    const link = within(await table()).getByRole("link", { name: /thread/ });
    expect(link.getAttribute("href")).toBe(`/w/${WORKSPACE_ID}/p/${PROJECT_ID}/threads/a%20b%2Fc`);
  });

  it("names a project entry without a link", async () => {
    renderApp(FEEDBACK, serving([entry({ target: "project", run_id: null, trace_id: null })]));
    const main = await table();
    expect(main.textContent).toContain("project");
    expect(within(main).queryByRole("link")).toBeNull();
  });

  it("opens the entry when another value of the row is clicked, not the target", async () => {
    const { router } = renderApp(FEEDBACK, serving([entry()]));
    const comment = await within(await table()).findByText(
      "states a policy the agent never received",
    );
    fireEvent.click(comment);
    await screen.findByRole("complementary", { name: "Feedback entry" });
    expect(router.state.location.pathname).toBe(FEEDBACK);
  });

  it("follows the target's link without opening the entry", async () => {
    const { router } = renderApp(FEEDBACK, serving([entry()]));
    fireEvent.click(within(await table()).getByRole("link", { name: "run 00000000" }));
    await waitFor(() => expect(router.state.location.pathname).toContain("/traces/"));
    expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull();
  });

  it("stretches the row's button over the row, a 44 px target", async () => {
    renderApp(FEEDBACK, serving([entry()]));
    const button = within(await table()).getByRole("button", { name: /^Open / });
    expect(button.className).toContain("row-opener");
    expect(button.className).toContain("after:inset-0");
    expect(button.className).toContain("min-h-11");
  });
});

describe("filters", () => {
  it("sends the key and source of the URL, repeated as the contract says", async () => {
    const { api } = renderApp(`${FEEDBACK}?key=tone&source=model`, serving([entry()]));
    await table();
    const query = listQueries(api)[0];
    expect(query?.getAll("key")).toEqual(["tone"]);
    expect(query?.getAll("source_type")).toEqual(["model"]);
  });

  it("drops a source of a hand-edited URL that does not exist", () => {
    expect(parseFeedbackSearch({ source: "nope", key: "" })).toEqual({
      key: undefined,
      source: undefined,
    });
    expect(parseFeedbackSearch({ source: "api", key: "tone" })).toEqual({
      key: "tone",
      source: "api",
    });
  });

  it("filters by source from the control, keeping the rows while it reads", async () => {
    let answerNext: (value: FeedbackPage) => void = () => {};
    let calls = 0;
    const { api, router } = renderApp(
      FEEDBACK,
      routes(() => {
        calls += 1;
        return calls === 1
          ? page([entry({ key: "first" })])
          : new Promise<FeedbackPage>((resolve) => {
              answerNext = resolve;
            });
      }),
    );
    await table();
    fireEvent.change(screen.getByLabelText("Source"), { target: { value: "app" } });
    await waitFor(() => expect(listQueries(api)).toHaveLength(2));
    expect(router.state.location.search).toMatchObject({ source: "app" });
    expect((await table()).textContent).toContain("first");
    act(() => answerNext(page([entry({ key: "second" })])));
    await waitFor(async () => expect((await table()).textContent).toContain("second"));
  });

  it("suggests the keys of the configs and of the last 30 days, sorted and once", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], {
        "GET /feedback-configs": () => ({
          items: [config("alpha", { type: "freeform" }), config("gamma", { type: "freeform" })],
        }),
        "GET /projects/{project_id}/stats": () => stats(["beta", "alpha"], ["delta"]),
      }),
    );
    await table();
    await waitFor(() => {
      const options = Array.from(document.querySelectorAll("header datalist option"));
      expect(options.map((option) => option.getAttribute("value"))).toEqual([
        "alpha",
        "beta",
        "delta",
        "gamma",
      ]);
    });
    const read = api.requestsTo("GET /projects/{project_id}/stats")[0]?.query;
    const span = Date.parse(read?.get("to") ?? "") - Date.parse(read?.get("from") ?? "");
    expect(span).toBe(30 * 86_400_000);
    expect(read?.get("interval")).toBe("1d");
  });

  it("keeps the screen when the suggestions cannot be read", async () => {
    renderApp(
      FEEDBACK,
      serving([entry()], {
        "GET /projects/{project_id}/stats": () => new ApiFailure(500, "internal", "no stats"),
      }),
    );
    await table();
    expect(screen.queryByText("no stats")).toBeNull();
  });
});

describe("states", () => {
  it("shows Loading while the first read is on its way", async () => {
    renderApp(
      FEEDBACK,
      routes(() => new Promise<FeedbackPage>(() => {})),
    );
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("says how feedback arrives when there is none", async () => {
    renderApp(FEEDBACK, serving([]));
    expect(await screen.findByText("No feedback yet")).toBeTruthy();
    expect(screen.getByText(/from evaluators, from review queues and from SDKs/)).toBeTruthy();
  });

  it("offers Clear filters when nothing matches, and keeps the keyboard's place", async () => {
    const { router } = renderApp(`${FEEDBACK}?key=tone`, serving([]));
    expect(await screen.findByText("Nothing matches these filters")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
    expect(document.activeElement).toBe(screen.getByLabelText("Filter by key"));
  });

  it("clears the key and the source together", async () => {
    const { router } = renderApp(`${FEEDBACK}?key=tone&source=api`, serving([]));
    fireEvent.click(await screen.findByRole("button", { name: "Clear filters" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
  });

  it("waits for the answer before it says nothing matches", async () => {
    let calls = 0;
    renderApp(
      FEEDBACK,
      routes(() => {
        calls += 1;
        return calls === 1 ? page([]) : new Promise<FeedbackPage>(() => {});
      }),
    );
    await screen.findByText("No feedback yet");
    fireEvent.change(screen.getByLabelText("Source"), { target: { value: "app" } });
    await screen.findByText("Loading ...");
    expect(screen.queryByText("No feedback yet")).toBeNull();
    expect(screen.queryByText("Nothing matches these filters")).toBeNull();
  });

  it("shows the failure in place of the rows, with its request id and retry", async () => {
    let calls = 0;
    renderApp(
      FEEDBACK,
      routes(() => {
        calls += 1;
        return calls === 1 ? new ApiFailure(500, "internal", "read failed") : page([entry()]);
      }),
    );
    await screen.findByText("Something went wrong in orrery");
    expect(screen.getByText("req-test")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await table();
  });

  it("keeps the rows with a stale note when a refresh fails", async () => {
    let calls = 0;
    renderApp(
      FEEDBACK,
      routes(() => {
        calls += 1;
        return calls === 1 ? page([entry()]) : new ApiFailure(500, "internal", "read failed");
      }),
    );
    await table();
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await screen.findByRole("alert");
    expect((await table()).textContent).toContain("correctness");
  });

  it("shows nothing of another workspace's rows, even by the same project id", async () => {
    const { router } = renderApp(
      FEEDBACK,
      routes(
        (request) =>
          request.headers.get("x-workspace-id") === WORKSPACE_ID
            ? page([entry({ key: "theirs" })])
            : new Promise<FeedbackPage>(() => {}),
        {
          "GET /workspaces": () => ({
            items: [workspace(), workspace(OTHER_WORKSPACE_ID, "Other")],
          }),
        },
      ),
    );
    expect((await table()).textContent).toContain("theirs");
    await act(() => router.history.push(`/w/${OTHER_WORKSPACE_ID}/p/${PROJECT_ID}/feedback`));
    await screen.findByText("Loading ...");
    expect(screen.queryByText("theirs")).toBeNull();
  });

  it("treats an entry on an open run like any other, and never polls", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(FEEDBACK, serving([entry()]));
    await table();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(listQueries(api)).toHaveLength(1);
  });

  it("does not keep another project's rows while its own are on their way", async () => {
    const { router } = renderApp(
      FEEDBACK,
      routes((request) =>
        request.query.get("project_id") === PROJECT_ID
          ? page([entry({ key: "theirs" })])
          : new Promise<FeedbackPage>(() => {}),
      ),
    );
    expect((await table()).textContent).toContain("theirs");
    await act(async () => {
      await router.navigate({
        to: "/w/$workspaceId/p/$projectId/feedback",
        params: { workspaceId: WORKSPACE_ID, projectId: OTHER_PROJECT_ID },
      });
    });
    await screen.findByText("Loading ...");
    expect(screen.queryByText("theirs")).toBeNull();
  });
});

describe("large data", () => {
  const paged = (pages: number): FeedbackRoute => {
    const items = Array.from({ length: pages }, () => Array.from({ length: 50 }, () => entry()));
    return (request) => {
      const at = Number(request.query.get("cursor") ?? 0);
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

  it("renders only the rows in view", async () => {
    renderApp(FEEDBACK, routes(paged(4)));
    expect(within(await table()).getAllByRole("row").length).toBeLessThan(60);
  });

  it("reads the next page by cursor on scrolling, and no page unasked", async () => {
    const { api } = renderApp(FEEDBACK, routes(paged(2)));
    await table();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("50 loaded, more to load"),
    );
    expect(listQueries(api)).toHaveLength(1);
    await scrollToEnd();
    await waitFor(() => expect(listQueries(api)).toHaveLength(2));
    expect(listQueries(api)[1]?.get("cursor")).toBe("1");
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("100 loaded"),
    );
  });

  const loadTwoPages = async (api: ReturnType<typeof renderApp>["api"]) => {
    await table();
    await scrollToEnd();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("100 loaded"),
    );
    expect(listQueries(api)).toHaveLength(2);
  };

  it("goes back to the first page on Refresh", async () => {
    const { api } = renderApp(FEEDBACK, routes(paged(2)));
    await loadTwoPages(api);
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("50 loaded, more to load"),
    );
    expect(listQueries(api)).toHaveLength(3);
    expect(listQueries(api)[2]?.has("cursor")).toBe(false);
  });

  it("does not read every loaded page again on coming back to it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api, router } = renderApp(FEEDBACK, routes(paged(2)));
    await loadTwoPages(api);
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = listQueries(api).length;
    await act(() => router.history.push(`/w/${WORKSPACE_ID}/projects`));
    await act(() => router.history.push(FEEDBACK));
    await table();
    await act(() => vi.advanceTimersByTimeAsync(50));
    expect(listQueries(api)).toHaveLength(before);
  });

  it("does not read every loaded page again when the connection returns", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(FEEDBACK, routes(paged(2)));
    await loadTwoPages(api);
    await act(() => vi.advanceTimersByTimeAsync(5300));
    const before = listQueries(api).length;
    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(listQueries(api)).toHaveLength(before);
  });

  it("shows an entry that two pages both returned once", async () => {
    const shared = entry({ key: "twice" });
    renderApp(
      FEEDBACK,
      routes((request) =>
        request.query.has("cursor")
          ? page([shared, entry({ key: "third" })])
          : page([shared, entry({ key: "first" })], "next"),
      ),
    );
    await table();
    await waitFor(() =>
      expect(document.querySelector("main output")?.textContent).toBe("3 loaded"),
    );
  });

  const nextPageFails = (): FeedbackRoute => {
    const first = Array.from({ length: 50 }, () => entry());
    return (request) =>
      request.query.has("cursor")
        ? new ApiFailure(500, "internal", "page two failed")
        : page(first, "1");
  };

  it("retries the page that failed, by its cursor", async () => {
    const { api } = renderApp(FEEDBACK, routes(nextPageFails()));
    await table();
    await scrollToEnd();
    await screen.findByRole("alert");
    const before = listQueries(api).length;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(listQueries(api).length).toBe(before + 1));
    expect(listQueries(api)[before]?.get("cursor")).toBe("1");
  });

  it("does not ask for a failed page again, however it answers", async () => {
    // A slow failure lets `loadingMore` go true and false, the change a retry would ride on.
    const first = Array.from({ length: 50 }, () => entry());
    const slowFailure: FeedbackRoute = (request) =>
      request.query.has("cursor")
        ? new Promise((resolve) => {
            setTimeout(() => resolve(new ApiFailure(500, "internal", "page two failed")), 10);
          })
        : page(first, "1");
    const { api } = renderApp(FEEDBACK, routes(slowFailure));
    await table();
    await scrollToEnd();
    await screen.findByRole("alert");
    const before = listQueries(api).length;
    await scrollToEnd();
    await act(() => new Promise((resolve) => setTimeout(resolve, 80)));
    expect(listQueries(api)).toHaveLength(before);
  });

  it("keeps a value collapsed until asked, with its numbers exact", async () => {
    const item = entry({ value: { amount: 1 } });
    const exact = JSON.stringify(item).replace('"amount":1', '"amount":12345678901234567890');
    renderApp(
      FEEDBACK,
      routes(() => page([item]), {
        "GET /feedback/{feedback_id}": () => new RawBody(exact),
      }),
    );
    const aside = await openEntry();
    const details = await waitFor(() => {
      const found = aside.querySelector("details");
      expect(found).not.toBeNull();
      return found as HTMLDetailsElement;
    });
    expect(details.open).toBe(false);
    await within(aside).findByText("12345678901234567890", {}, { timeout: 2000 });
  });

  it("keeps a nested number of a correction exact", async () => {
    const item = entry({ correction: { amount: 1 } });
    const exact = JSON.stringify(item).replace('"amount":1', '"amount":98765432109876543210');
    renderApp(
      FEEDBACK,
      routes(() => page([item]), {
        "GET /feedback/{feedback_id}": () => new RawBody(exact),
      }),
    );
    const aside = await openEntry();
    const number = await within(aside).findByText("98765432109876543210", {}, { timeout: 2000 });
    expect(number).toBeTruthy();
  });

  it("shows a bare number in value and correction exactly as sent", async () => {
    const item = entry({ value: 7, correction: 8 });
    const exact = JSON.stringify(item)
      .replace('"value":7', '"value":12345678901234567890')
      .replace('"correction":8', '"correction":98765432109876543210');
    renderApp(
      FEEDBACK,
      routes(() => page([item]), {
        "GET /feedback/{feedback_id}": () => new RawBody(exact),
      }),
    );
    const aside = await openEntry();
    await within(aside).findByText("12345678901234567890");
    expect(aside.textContent).toContain("98765432109876543210");
  });

  it("reads the entry off the main thread", async () => {
    const item = entry();
    renderApp(FEEDBACK, serving([item]));
    await openEntry();
    await waitFor(() => expect(vi.mocked(decodeFeedback)).toHaveBeenCalled());
    expect(vi.mocked(decodeFeedback).mock.lastCall?.[0]).toContain(item.id);
  });

  it("collapses a long value, and shows a short one as it is", async () => {
    const long = entry({ key: "long", value: "x".repeat(81) });
    const short = entry({ key: "short", value: "x".repeat(80) });
    renderApp(FEEDBACK, serving([long, short]));
    const aside = await openEntry(/Open long/);
    await within(aside).findByText("Value");
    expect(aside.querySelector("details")).not.toBeNull();
    fireEvent.click(within(aside).getByRole("button", { name: "Close" }));
    const shortAside = await openEntry(/Open short/);
    expect(shortAside.querySelector("details")).toBeNull();
    expect(shortAside.textContent).toContain("x".repeat(80));
  });

  it("shows a long correction collapsed under its name", async () => {
    const item = entry({ correction: { fixed: "x".repeat(200) } });
    renderApp(FEEDBACK, serving([item]));
    const aside = await openEntry();
    const summary = await within(aside).findByText("Correction");
    expect((summary.closest("details") as HTMLDetailsElement).open).toBe(false);
  });
});

describe("one entry", () => {
  it("opens beside the list, takes the keyboard, and gives it back on Close", async () => {
    renderApp(FEEDBACK, serving([entry()]));
    const opener = within(await table()).getByRole("button", { name: /^Open / });
    fireEvent.click(opener);
    const aside = await screen.findByRole("complementary", { name: "Feedback entry" });
    expect(document.activeElement).toBe(within(aside).getByRole("heading", { name: "Entry" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Close" }));
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull(),
    );
    expect(document.activeElement).toBe(opener);
  });

  it("marks its row selected, on soft when the row is an error", async () => {
    renderApp(FEEDBACK, serving([entry({ key: "bad", is_error: true })]));
    await openEntry();
    const rows = within(await table()).getAllByRole("row");
    expect(rows[1]?.getAttribute("aria-selected")).toBe("true");
    expect(rows[1]?.className).toContain("bg-soft");
  });

  it("tells assistive technology which row is open", async () => {
    renderApp(FEEDBACK, serving([entry({ key: "first" }), entry({ key: "second" })]));
    await openEntry(/Open first/);
    const buttons = within(await table()).getAllByRole("button", { name: /^Open / });
    expect(buttons[0]?.getAttribute("aria-current")).toBe("true");
    expect(buttons[1]?.getAttribute("aria-current")).toBeNull();
  });

  it("shows the entry as read again, not as the row had it", async () => {
    const item = entry({ comment: "as listed" });
    renderApp(
      FEEDBACK,
      routes(() => page([item]), {
        "GET /feedback/{feedback_id}": () => ({ ...item, comment: "as read again" }),
      }),
    );
    const aside = await openEntry();
    await within(aside).findByText("as read again");
    expect(aside.textContent).not.toContain("as listed");
  });

  it("closes the panel for good when a filter drops its row", async () => {
    const item = entry({ source_type: "model" });
    renderApp(
      FEEDBACK,
      routes((request) => page(request.query.get("source_type") === "api" ? [] : [item]), {
        "GET /feedback/{feedback_id}": () => item,
      }),
    );
    await openEntry();
    const source = screen.getByLabelText("Source");
    source.focus();
    fireEvent.change(source, { target: { value: "api" } });
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull(),
    );
    fireEvent.change(source, { target: { value: "" } });
    await table();
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull();
    expect(document.activeElement).toBe(source);
  });

  it("hands the keyboard to the table when the row of the open panel goes away", async () => {
    const item = entry();
    const { router } = renderApp(
      FEEDBACK,
      routes((request) => page(request.query.has("key") ? [entry({ key: "other" })] : [item]), {
        "GET /feedback/{feedback_id}": () => item,
      }),
    );
    const aside = await openEntry();
    expect(aside.contains(document.activeElement)).toBe(true);
    await act(() => router.history.push(`${FEEDBACK}?key=other`));
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull(),
    );
    expect(document.activeElement).toBe(await table());
  });

  it("links a model entry to its evaluator's run", async () => {
    renderApp(FEEDBACK, serving([entry({ source_type: "model", source_run_id: EVALUATOR_RUN })]));
    const aside = await openEntry();
    const link = await within(aside).findByRole("link", { name: "Open the evaluator's run" });
    expect(link.getAttribute("href")).toBe(
      `/w/${WORKSPACE_ID}/traces/${EVALUATOR_RUN}?step=${EVALUATOR_RUN}`,
    );
  });

  it("gives no evaluator link to an entry that did not come from one", async () => {
    renderApp(FEEDBACK, serving([entry({ source_type: "api", source_run_id: EVALUATOR_RUN })]));
    const aside = await openEntry();
    await within(aside).findByRole("button", { name: "Edit" });
    expect(within(aside).queryByRole("link", { name: "Open the evaluator's run" })).toBeNull();
  });

  it("keeps the row and says so when the entry cannot be read again", async () => {
    renderApp(
      FEEDBACK,
      routes(() => page([entry()])),
    );
    const aside = await openEntry();
    await within(aside).findByText(/Not found/i);
    expect((await table()).textContent).toContain("correctness");
    expect(within(aside).getByRole("button", { name: "Edit" })).toBeTruthy();
  });

  it("deletes after asking, then hands the keyboard to the table", async () => {
    let items = [entry({ key: "first" }), entry({ key: "second" })];
    const { api } = renderApp(
      FEEDBACK,
      routes(() => page(items), {
        "GET /feedback/{feedback_id}": (request) =>
          items.find((item) => item.id === request.path.split("/").at(-1)) ??
          new ApiFailure(404, "not_found", "gone"),
        "DELETE /feedback/{feedback_id}": () => {
          items = items.slice(1);
          return undefined;
        },
      }),
    );
    const aside = await openEntry(/Open first/);
    fireEvent.click(await within(aside).findByRole("button", { name: "Delete" }));
    expect(document.activeElement).toBe(within(aside).getByRole("button", { name: "Keep it" }));
    fireEvent.click(within(aside).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(api.requestsTo("DELETE /feedback/{feedback_id}")).toHaveLength(1));
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Feedback entry" })).toBeNull(),
    );
    expect(document.activeElement).toBe(await table());
    await waitFor(async () => expect((await table()).textContent).not.toContain("first"));
  });
});

describe("the form, by the key's config", () => {
  const openAdd = async () => {
    await table();
    fireEvent.click(screen.getByRole("button", { name: "Add feedback" }));
    return screen.findByRole("complementary", { name: "Add feedback" });
  };

  const configs = () => ({
    "GET /feedback-configs": () => ({
      items: [
        config("rating", { type: "continuous", min: 0, max: 5 }),
        config("tone", {
          type: "categorical",
          categories: [
            { value: 0, label: "rude" },
            { value: 1, label: "polite" },
          ],
        }),
        config("note", { type: "freeform" }),
      ],
    }),
  });

  const type = (aside: HTMLElement, label: string | RegExp, value: string) =>
    fireEvent.change(within(aside).getByLabelText(label), { target: { value } });

  const add = (aside: HTMLElement) =>
    fireEvent.click(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1) as HTMLElement,
    );

  it("sends a score of 0, from a number and from a category", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
    );
    const number = await openAdd();
    type(number, /^Key/, "rating");
    type(number, /^Score/, "0");
    add(number);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({ score: 0 });
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Add feedback" })).toBeNull(),
    );
    const category = await openAdd();
    type(category, /^Key/, "tone");
    type(category, "Score", "0");
    add(category);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(2));
    expect(api.requestsTo("POST /feedback")[1]?.body).toMatchObject({ score: 0 });
  });

  it("writes a project entry and no other target from this page", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "note");
    add(aside);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
    expect(body.project_id).toBe(PROJECT_ID);
    for (const other of ["run_id", "trace_id", "thread_id"]) {
      expect(body).not.toHaveProperty(other);
    }
  });

  it("trims the key, for its config and for what is sent", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "  rating  ");
    type(aside, "Score (0 to 5)", "3");
    add(aside);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    expect(api.requestsTo("POST /feedback")[0]?.body).toMatchObject({ key: "rating", score: 3 });
  });

  it("forgets text typed on one key's kind when the key changes", async () => {
    renderApp(FEEDBACK, serving([entry()], configs()));
    const aside = await openAdd();
    type(aside, /^Key/, "note");
    type(aside, "Value", "typed for note");
    type(aside, /^Key/, "another");
    expect(within(aside).getByLabelText<HTMLInputElement>("Value").value).toBe("");
  });

  it("offers no score or value while the configs are on their way", async () => {
    renderApp(
      FEEDBACK,
      serving([entry()], {
        "GET /feedback-configs": () => new Promise<never>(() => {}),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    expect(within(aside).getByText("Loading ...")).toBeTruthy();
    expect(within(aside).queryByLabelText("Value")).toBeNull();
    expect(within(aside).queryByLabelText(/^Score/)).toBeNull();
  });

  it("says the configs could not be read, offers no field, and sends neither", async () => {
    let failing = true;
    renderApp(
      FEEDBACK,
      serving([entry()], {
        "GET /feedback-configs": () =>
          failing
            ? new ApiFailure(500, "internal", "configs failed")
            : {
                items: [config("rating", { type: "continuous", min: 0, max: 5 })],
              },
        "POST /feedback": () => entry(),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    await within(aside).findByText(/depend on this key's config/);
    expect(within(aside).getByRole("alert")).toBeTruthy();
    expect(within(aside).queryByLabelText("Value")).toBeNull();
    expect(within(aside).queryByLabelText(/^Score/)).toBeNull();

    failing = false;
    fireEvent.click(within(aside).getByRole("button", { name: "Try again" }));
    await within(aside).findByLabelText("Score (0 to 5)");
    expect(within(aside).queryByRole("alert")).toBeNull();
    expect(document.activeElement).toBe(
      within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1),
    );
  });

  it("sends only the key and comment when the configs cannot be read", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], {
        "GET /feedback-configs": () => new ApiFailure(500, "internal", "configs failed"),
        "POST /feedback": () => entry(),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    await within(aside).findByRole("alert");
    type(aside, "Comment", "still worth saying");
    add(aside);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
    expect(body.comment).toBe("still worth saying");
    expect(body).not.toHaveProperty("score");
    expect(body).not.toHaveProperty("value");
  });

  it("takes a number within the bounds for a continuous key", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    const score = await within(aside).findByLabelText<HTMLInputElement>("Score (0 to 5)");
    expect(score.type).toBe("number");
    expect(score.min).toBe("0");
    expect(score.max).toBe("5");
    expect(within(aside).queryByLabelText("Value")).toBeNull();
    type(aside, /^Score/, "4.5");
    add(aside);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({
      key: "rating",
      score: 4.5,
      project_id: PROJECT_ID,
      source_type: "app",
    });
    expect(typeof body.id).toBe("string");
    expect(body).not.toHaveProperty("value");
  });

  it("offers the categories of a categorical key by name", async () => {
    renderApp(FEEDBACK, serving([entry()], configs()));
    const aside = await openAdd();
    type(aside, /^Key/, "tone");
    const score = await within(aside).findByLabelText<HTMLSelectElement>("Score");
    expect(Array.from(score.options).map((option) => option.textContent)).toEqual([
      "No score",
      "rude",
      "polite",
    ]);
  });

  it.each(["note", "nothing-configured"])(
    "takes free text for the key %s, and sends it as the value",
    async (key) => {
      const { api } = renderApp(
        FEEDBACK,
        serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
      );
      const aside = await openAdd();
      type(aside, /^Key/, key);
      expect(within(aside).queryByLabelText(/^Score/)).toBeNull();
      type(aside, "Value", "reads fine");
      add(aside);
      await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
      const body = api.requestsTo("POST /feedback")[0]?.body as Record<string, unknown>;
      expect(body.value).toBe("reads fine");
      expect(body).not.toHaveProperty("score");
    },
  );

  it("forgets a score picked on one key's scale when the key changes", async () => {
    const { api } = renderApp(
      FEEDBACK,
      serving([entry()], { ...configs(), "POST /feedback": () => entry() }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    type(aside, /^Score/, "4");
    type(aside, /^Key/, "tone");
    expect(within(aside).getByLabelText<HTMLSelectElement>("Score").value).toBe("");
    add(aside);
    await waitFor(() => expect(api.requestsTo("POST /feedback")).toHaveLength(1));
    expect(api.requestsTo("POST /feedback")[0]?.body).not.toHaveProperty("score");
  });

  it("marks the field a 400 names, and keeps what was typed", async () => {
    renderApp(
      FEEDBACK,
      serving([entry()], {
        ...configs(),
        "POST /feedback": () =>
          new ApiFailure(400, "validation", "score is outside the bounds", {
            details: { field: "score" },
          }),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "rating");
    type(aside, /^Score/, "4");
    add(aside);
    await within(aside).findByText("score is outside the bounds");
    const score = within(aside).getByLabelText<HTMLInputElement>(/^Score/);
    expect(score.getAttribute("aria-invalid")).toBe("true");
    expect(score.value).toBe("4");
    // Marked for the eye, and tied to the message that says why.
    expect(score.className).toContain("aria-invalid:border-accent");
    const message = document.getElementById(score.getAttribute("aria-describedby") ?? "");
    expect(message?.getAttribute("role")).toBe("alert");
    expect(message?.textContent).toContain("score is outside the bounds");
  });

  it("ties a blank key to its message", async () => {
    renderApp(FEEDBACK, serving([entry()], configs()));
    const aside = await openAdd();
    add(aside);
    const message = await within(aside).findByText("Feedback needs a key.");
    const key = within(aside).getByLabelText(/^Key/);
    expect(key.getAttribute("aria-invalid")).toBe("true");
    expect(key.getAttribute("aria-describedby")).toBe(message.id);
  });

  it("brings the focused button back into view when a refusal moves it down", async () => {
    const scrolled = vi.fn<() => void>();
    vi.spyOn(HTMLElement.prototype, "scrollIntoView").mockImplementation(scrolled);
    renderApp(
      FEEDBACK,
      serving([entry()], {
        ...configs(),
        "POST /feedback": () => new ApiFailure(400, "validation", "refused"),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "note");
    const submit = within(aside).getAllByRole("button", { name: "Add feedback" }).at(-1);
    (submit as HTMLElement).focus();
    add(aside);
    await within(aside).findByText("refused");
    await waitFor(() => expect(scrolled).toHaveBeenCalledWith({ block: "nearest" }));
    expect(scrolled.mock.contexts[0]).toBe(submit);
  });

  it("leaves the scroll alone when the keyboard is on a field", async () => {
    const scrolled = vi.fn<() => void>();
    vi.spyOn(HTMLElement.prototype, "scrollIntoView").mockImplementation(scrolled);
    renderApp(
      FEEDBACK,
      serving([entry()], {
        ...configs(),
        "POST /feedback": () => new ApiFailure(400, "validation", "refused"),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "note");
    add(aside);
    await within(aside).findByText("refused");
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(scrolled).not.toHaveBeenCalled();
  });

  it("marks a refused free-text value", async () => {
    renderApp(
      FEEDBACK,
      serving([entry()], {
        "POST /feedback": () =>
          new ApiFailure(400, "validation", "value is refused", {
            details: { field: "value" },
          }),
      }),
    );
    const aside = await openAdd();
    type(aside, /^Key/, "anything");
    type(aside, "Value", "x");
    add(aside);
    await within(aside).findByText("value is refused");
    expect(within(aside).getByLabelText("Value").getAttribute("aria-invalid")).toBe("true");
  });

  it("hands the keyboard back to Add feedback when the form closes", async () => {
    renderApp(FEEDBACK, serving([entry()]));
    const aside = await openAdd();
    fireEvent.click(within(aside).getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(screen.queryByRole("complementary", { name: "Add feedback" })).toBeNull(),
    );
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Add feedback" }));
  });

  const openEdit = async (item: Feedback, extra: FakeRoutes = {}) => {
    const rendered = renderApp(
      FEEDBACK,
      serving([item], {
        ...configs(),
        "PATCH /feedback/{feedback_id}": () => item,
        ...extra,
      }),
    );
    const aside = await openEntry();
    fireEvent.click(await within(aside).findByRole("button", { name: "Edit" }));
    return { aside, api: rendered.api };
  };

  const save = async (aside: HTMLElement, api: ReturnType<typeof renderApp>["api"]) => {
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.requestsTo("PATCH /feedback/{feedback_id}")).toHaveLength(1));
    return api.requestsTo("PATCH /feedback/{feedback_id}")[0];
  };

  it("edits as a merge patch, sending only what changed", async () => {
    const { aside, api } = await openEdit(entry({ key: "note", score: null, value: "old" }));
    type(aside, "Value", "new");
    const request = await save(aside, api);
    expect(request?.body).toEqual({ value: "new" });
    expect(request?.headers.get("content-type")).toContain("application/merge-patch+json");
  });

  it("clears a free-text value with null", async () => {
    const { aside, api } = await openEdit(entry({ key: "note", score: null, value: "old" }));
    type(aside, "Value", "");
    expect((await save(aside, api))?.body).toEqual({ value: null });
  });

  it("keeps a score the entry holds correctable when its key has no config", async () => {
    const { aside, api } = await openEdit(entry({ key: "unconfigured", score: 0.2 }));
    type(aside, /^Score/, "0.9");
    expect((await save(aside, api))?.body).toEqual({ score: 0.9 });
  });

  it("offers a JSON value for reading only, never sending it back", async () => {
    const item = entry({ key: "note", score: null, value: { a: 1 } });
    const { aside, api } = await openEdit(item);
    expect(within(aside).queryByLabelText("Value")).toBeNull();
    type(aside, "Comment", "looked again");
    expect((await save(aside, api))?.body).toEqual({ comment: "looked again" });
  });

  it("marks a free-text value the patch had refused", async () => {
    const { aside } = await openEdit(entry({ key: "note", score: null, value: "old" }), {
      "PATCH /feedback/{feedback_id}": () =>
        new ApiFailure(400, "validation", "value is refused", {
          details: { field: "value" },
        }),
    });
    type(aside, "Value", "new");
    fireEvent.click(within(aside).getByRole("button", { name: "Save" }));
    await within(aside).findByText("value is refused");
    expect(within(aside).getByLabelText("Value").getAttribute("aria-invalid")).toBe("true");
  });

  it("reads the list again after an edit", async () => {
    const item = entry({ key: "note", score: null, value: "old" });
    const { aside, api } = await openEdit(item);
    const before = listQueries(api).length;
    type(aside, "Value", "new");
    await save(aside, api);
    await waitFor(() => expect(listQueries(api).length).toBeGreaterThan(before));
  });

  it("lets the comment change on an entry whose stored score has left the bounds", async () => {
    const { aside, api } = await openEdit(entry({ key: "rating", score: 9 }));
    const score = within(aside).getByLabelText<HTMLInputElement>("Score (0 to 5)");
    expect(score.max).toBe("");
    type(aside, "Comment", "looked again");
    expect((await save(aside, api))?.body).toEqual({ comment: "looked again" });
  });

  it("checks the bounds again once the score itself changes", async () => {
    const { aside } = await openEdit(entry({ key: "rating", score: 9 }));
    type(aside, /^Score/, "8");
    const score = within(aside).getByLabelText<HTMLInputElement>("Score (0 to 5)");
    expect(score.min).toBe("0");
    expect(score.max).toBe("5");
  });

  it("leaves only the comment while the configs cannot be read", async () => {
    const { aside, api } = await openEdit(entry({ key: "rating", score: 2, value: "two" }), {
      "GET /feedback-configs": () => new ApiFailure(500, "internal", "configs failed"),
    });
    await within(aside).findByRole("alert");
    expect(within(aside).queryByLabelText(/^Score/)).toBeNull();
    expect(within(aside).queryByLabelText("Value")).toBeNull();
    type(aside, "Comment", "still here");
    expect((await save(aside, api))?.body).toEqual({ comment: "still here" });
  });

  it("clears a category's value along with its score", async () => {
    const { aside, api } = await openEdit(entry({ key: "tone", score: 0, value: "rude" }));
    type(aside, "Score", "");
    expect((await save(aside, api))?.body).toEqual({ score: null, value: null });
  });

  it("moves a category's number along with its score", async () => {
    const { aside, api } = await openEdit(entry({ key: "tone", score: 0, value: 0 }));
    type(aside, "Score", "1");
    expect((await save(aside, api))?.body).toEqual({ score: 1, value: 1 });
  });

  it("leaves a value that names no category alone when the score moves", async () => {
    const { aside, api } = await openEdit(entry({ key: "tone", score: 0, value: "about tone" }));
    type(aside, "Score", "1");
    expect((await save(aside, api))?.body).toEqual({ score: 1 });
  });

  it("moves a category's label along with its score", async () => {
    const { aside, api } = await openEdit(entry({ key: "tone", score: 0, value: "rude" }));
    type(aside, "Score", "1");
    expect((await save(aside, api))?.body).toEqual({ score: 1, value: "polite" });
  });

  it("shows a stored score that its category list no longer has", async () => {
    const { aside } = await openEdit(entry({ key: "tone", score: 7, value: undefined }));
    const score = within(aside).getByLabelText<HTMLSelectElement>("Score");
    expect(score.value).toBe("7");
    expect(Array.from(score.options).map((option) => option.textContent)).toContain("7");
  });
});
