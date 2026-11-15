import { focusManager, onlineManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes, RawBody } from "../../test/fake-api.ts";
import { WORKSPACE_ID, workspace } from "../../test/fixtures.ts";
import { giveElementsASize, gridFloor } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";
import { parseJobsSearch } from "./jobs-search.ts";

type Job = components["schemas"]["Job"];

const JOBS = `/w/${WORKSPACE_ID}/settings/jobs`;
const JOB_ID = "00000000-0000-4000-8000-000000000a11";
const RULE_ID = "00000000-0000-4000-8000-000000000b22";
const EXPERIMENT_ID = "00000000-0000-4000-8000-000000000c33";
const JOB_PAGE = `${JOBS}/${JOB_ID}`;

function job(fields: Partial<Job> = {}): Job {
  return {
    id: JOB_ID,
    workspace_id: WORKSPACE_ID,
    kind: "evaluate_run",
    payload: { run_id: "r1" },
    status: "succeeded",
    priority: "interactive",
    attempts: 1,
    max_attempts: 3,
    run_after: "2026-11-01T00:00:00.000000Z",
    idempotency_key: "idem-1",
    usage: { prompt_tokens: 120, completion_tokens: 30, llm_calls: 1 },
    created_at: "2026-11-01T00:00:00.000000Z",
    updated_at: "2026-11-01T00:00:05.000000Z",
    finished_at: "2026-11-01T00:00:05.000000Z",
    result: { ok: true },
    ...fields,
  };
}

const routes = (extra: FakeRoutes = {}): FakeRoutes => ({
  "GET /workspaces": () => ({ items: [workspace()] }),
  "GET /projects": () => ({ items: [], next_cursor: null }),
  ...extra,
});

const withJobs = (items: Job[], extra: FakeRoutes = {}) =>
  routes({ "GET /jobs": () => ({ items, next_cursor: null }), ...extra });

const withJob = (detail: Job, extra: FakeRoutes = {}) =>
  routes({ "GET /jobs/{job_id}": () => detail, ...extra });

const fakeTimers = () =>
  vi.useFakeTimers({
    shouldAdvanceTime: true,
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
  });

const field = (label: string) => screen.findByLabelText(label);

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  window.sessionStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  removeSize();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  focusManager.setFocused(undefined);
  onlineManager.setOnline(true);
});

/** A first page of 50 rows and a second of one, recording the cursor of each read. */
const twoPagesOfJobs = (asked: (string | null)[]): FakeRoutes["GET /jobs"] => {
  return (request) => {
    const cursor = request.query.get("cursor");
    asked.push(cursor);
    return cursor === null
      ? {
          items: [
            job(),
            ...Array.from({ length: 49 }, (_, index) =>
              job({ id: `00000000-0000-4000-8000-${String(index).padStart(12, "0")}` }),
            ),
          ],
          next_cursor: "c2",
        }
      : { items: [job({ id: "00000000-0000-4000-8000-000000000999" })], next_cursor: null };
  };
};

const scrollToEnd = async (name: string) => {
  const scroller = screen.getByRole("table", { name }).parentElement as HTMLElement;
  scroller.scrollTop = 44 * 50;
  fireEvent.scroll(scroller);
  return scroller;
};

/** Slow enough that the page in flight is drawn, as it is over a real network. */
const slowFailure = () =>
  new Promise<ApiFailure>((resolve) =>
    setTimeout(() => resolve(new ApiFailure(500, "internal", "broke")), 20),
  );

describe("parseJobsSearch", () => {
  it("keeps what it understands and drops the rest", () => {
    expect(
      parseJobsSearch({ status: "failed", kind: "evaluate_run", rule_id: " x ", extra: 1 }),
    ).toEqual({ status: "failed", kind: "evaluate_run", rule_id: "x", experiment_id: undefined });
    expect(parseJobsSearch({ status: "lost", kind: 7, rule_id: "  " })).toEqual({
      status: undefined,
      kind: "7",
      rule_id: undefined,
      experiment_id: undefined,
    });
  });
});

describe("the list of jobs", () => {
  it("shows the loading state until the jobs arrive", async () => {
    let answer = (_value: { items: Job[]; next_cursor: string | null }) => {};
    const gate = new Promise<{ items: Job[]; next_cursor: string | null }>((resolve) => {
      answer = resolve;
    });
    renderApp(JOBS, routes({ "GET /jobs": () => gate }));
    expect(await screen.findByText("Loading ...")).toBeDefined();
    await act(async () => answer({ items: [job()], next_cursor: null }));
    expect(await screen.findByRole("table", { name: "Jobs" })).toBeDefined();
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it("says nothing exists yet, apart from nothing matching", async () => {
    const { router } = renderApp(JOBS, withJobs([]));
    expect(await screen.findByText("No jobs yet")).toBeDefined();
    expect(screen.getByText("0 jobs")).toBeDefined();
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/settings/jobs",
        params: { workspaceId: WORKSPACE_ID },
        search: { status: "failed" },
      }),
    );
    expect(await screen.findByText("No jobs match these filters")).toBeDefined();
    expect(screen.queryByText("No jobs yet")).toBeNull();
  });

  it("shows an error with its request id in place of the table, and retries", async () => {
    let calls = 0;
    renderApp(
      JOBS,
      routes({
        "GET /jobs": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "broke")
            : { items: [job()], next_cursor: null };
        },
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("req-test")).toBeDefined();
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("table", { name: "Jobs" })).toBeDefined();
  });

  it("hands Try again's focus to Refresh when the error goes away", async () => {
    let calls = 0;
    renderApp(
      JOBS,
      routes({
        "GET /jobs": () => {
          calls += 1;
          return calls === 1
            ? new ApiFailure(500, "internal", "broke")
            : { items: [job()], next_cursor: null };
        },
      }),
    );
    const again = within(await screen.findByRole("alert")).getByRole("button", {
      name: "Try again",
    });
    again.focus();
    fireEvent.click(again);
    await screen.findByRole("table", { name: "Jobs" });
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Refresh" }));
  });

  it("hands the stale note's Try again focus to Refresh", async () => {
    let fail = false;
    const { queryClient } = renderApp(
      JOBS,
      routes({
        "GET /jobs": () =>
          fail ? new ApiFailure(500, "internal", "broke") : { items: [job()], next_cursor: null },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    fail = true;
    await act(() => queryClient.refetchQueries());
    await screen.findByText("What is shown may be out of date.");
    fail = false;
    const again = screen.getByRole("button", { name: "Try again" });
    again.focus();
    fireEvent.click(again);
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Refresh" }));
  });

  it("marks the filter the server refuses, and shows the request id", async () => {
    renderApp(
      `${JOBS}?rule_id=nope`,
      routes({
        "GET /jobs": () =>
          new ApiFailure(400, "invalid", "must be a UUID", { details: { field: "rule_id" } }),
      }),
    );
    expect(await screen.findByText("must be a UUID")).toBeDefined();
    expect((await field("Rule id")).getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByText("req-test")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("keeps rows on screen with a note when a later read fails", async () => {
    let fail = false;
    const { queryClient } = renderApp(
      JOBS,
      routes({
        "GET /jobs": () =>
          fail ? new ApiFailure(500, "internal", "broke") : { items: [job()], next_cursor: null },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    fail = true;
    await act(() => queryClient.refetchQueries());
    expect(await screen.findByText("What is shown may be out of date.")).toBeDefined();
    expect(screen.getByRole("table", { name: "Jobs" })).toBeDefined();
  });

  it("shows each job with its status word, attempts and a link to its page", async () => {
    renderApp(
      JOBS,
      withJobs([
        job({ kind: "run_experiment_target", attempts: 2, max_attempts: 3 }),
        job({
          id: "00000000-0000-4000-8000-000000000a12",
          status: "failed",
          attempts: 3,
          last_error: "provider said 500",
        }),
      ]),
    );
    const table = await screen.findByRole("table", { name: "Jobs" });
    const link = within(table).getByRole("link", { name: JOB_ID });
    expect(link.getAttribute("href")).toBe(`${JOBS}/${JOB_ID}`);
    expect(link.closest('[role="row"]')?.textContent).toContain("run_experiment_target");
    expect(link.closest('[role="row"]')?.textContent).toContain("2 of 3");
    expect(screen.getByText("provider said 500").closest("[title]")?.className).toContain(
      "text-accent",
    );
    expect(within(table).getByText("failed").className).toContain("text-accent");
    expect(within(table).getByText("succeeded").className).toContain("text-muted");
    expect(screen.getByText("2 jobs")).toBeDefined();
  });

  it("counts only the attempts a job consumed, not its requeues", async () => {
    // Seven leases, five of them ended because orrery could not answer (ADR 0039).
    renderApp(
      JOBS,
      withJobs([job({ status: "queued", attempts: 7, requeues: 5, charged_attempts: 2 })]),
    );
    const table = await screen.findByRole("table", { name: "Jobs" });
    const row = within(table).getByRole("link", { name: JOB_ID }).closest('[role="row"]');
    expect(row?.textContent).toContain("2 of 3");
    expect(row?.textContent).not.toContain("7 of 3");
  });

  it("shows a job that retried after an error without calling it failed", async () => {
    renderApp(JOBS, withJobs([job({ status: "queued", last_error: "lease expired" })]));
    await screen.findByRole("table", { name: "Jobs" });
    expect(screen.getByText("lease expired").closest("[title]")?.className).not.toContain(
      "text-accent",
    );
  });

  it("holds a table wide enough for its tracks, which scrolls by itself", async () => {
    renderApp(JOBS, withJobs([job()]));
    const table = await screen.findByRole("table", { name: "Jobs" });
    expect(table.getAttribute("style") ?? "").toContain("min-width: 1016px");
    expect(gridFloor("270px 160px 90px 80px minmax(140px, 2fr) 90px 90px")).toBe(1016);
  });

  it("says a worker must be running while a queued job is on the page", async () => {
    renderApp(JOBS, withJobs([job({ status: "queued" })]));
    expect(await screen.findByText(/Queued jobs wait for a worker/)).toBeDefined();
  });

  it("does not mention workers when nothing is queued", async () => {
    renderApp(JOBS, withJobs([job()]));
    await screen.findByRole("table", { name: "Jobs" });
    expect(screen.queryByText(/Queued jobs wait for a worker/)).toBeNull();
  });

  it("sends the filters from the URL, repeated as the contract's arrays", async () => {
    const { api } = renderApp(
      `${JOBS}?status=failed&kind=evaluate_run&rule_id=${RULE_ID}&experiment_id=${EXPERIMENT_ID}`,
      withJobs([job()]),
    );
    await screen.findByRole("table", { name: "Jobs" });
    const query = api.requestsTo("GET /jobs")[0]?.query;
    expect(query?.getAll("status")).toEqual(["failed"]);
    expect(query?.getAll("kind")).toEqual(["evaluate_run"]);
    expect(query?.get("rule_id")).toBe(RULE_ID);
    expect(query?.get("experiment_id")).toBe(EXPERIMENT_ID);
    expect(query?.get("limit")).toBe("50");
    expect(((await field("Status")) as HTMLSelectElement).value).toBe("failed");
    expect(((await field("Kind")) as HTMLSelectElement).value).toBe("evaluate_run");
  });

  it("shows a kind it does not know as selected, and still lists its jobs", async () => {
    const { api } = renderApp(
      `${JOBS}?kind=future_kind`,
      withJobs([job({ kind: "future_kind" as Job["kind"] })]),
    );
    await screen.findByRole("table", { name: "Jobs" });
    expect(api.requestsTo("GET /jobs")[0]?.query.getAll("kind")).toEqual(["future_kind"]);
    expect(((await field("Kind")) as HTMLSelectElement).value).toBe("future_kind");
    expect(screen.getAllByText("future_kind").length).toBeGreaterThan(1);
  });

  it("applies the filter form to the URL, and Clear empties it", async () => {
    const { router, api } = renderApp(JOBS, withJobs([job()]));
    await screen.findByRole("table", { name: "Jobs" });
    fireEvent.change(await field("Status"), { target: { value: "queued" } });
    fireEvent.change(await field("Kind"), { target: { value: "credential_check" } });
    fireEvent.change(await field("Rule id"), { target: { value: RULE_ID } });
    fireEvent.submit(screen.getByRole("form", { name: "Filters" }));
    await waitFor(() =>
      expect(router.state.location.search).toEqual({
        status: "queued",
        kind: "credential_check",
        rule_id: RULE_ID,
      }),
    );
    await waitFor(() =>
      expect(api.requestsTo("GET /jobs").at(-1)?.query.get("rule_id")).toBe(RULE_ID),
    );
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
    await waitFor(() =>
      expect((screen.getByLabelText("Status") as HTMLSelectElement).value).toBe(""),
    );
    expect((screen.getByLabelText("Rule id") as HTMLInputElement).value).toBe("");
  });

  it("Clear empties text typed but not applied, with no filter in the URL", async () => {
    const { router } = renderApp(JOBS, withJobs([job()]));
    await screen.findByRole("table", { name: "Jobs" });
    fireEvent.change(await field("Rule id"), { target: { value: "typed" } });
    fireEvent.change(await field("Status"), { target: { value: "queued" } });
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    expect((screen.getByLabelText("Rule id") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("Status") as HTMLSelectElement).value).toBe("");
    expect(router.state.location.search).toEqual({});
  });

  it("keeps its rows while a new filter loads, then shows the answer", async () => {
    let answer = (_value: { items: Job[]; next_cursor: string | null }) => {};
    const slow = new Promise<{ items: Job[]; next_cursor: string | null }>((resolve) => {
      answer = resolve;
    });
    const { router } = renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) =>
          request.query.get("status") === "failed" ? slow : { items: [job()], next_cursor: null },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/settings/jobs",
        params: { workspaceId: WORKSPACE_ID },
        search: { status: "failed" },
      }),
    );
    expect(screen.getByRole("table", { name: "Jobs" })).toBeDefined();
    expect(screen.queryByText("No jobs match these filters")).toBeNull();
    await act(async () => answer({ items: [], next_cursor: null }));
    expect(await screen.findByText("No jobs match these filters")).toBeDefined();
  });

  it("says nothing about a new filter's result until it has one", async () => {
    let answer = (_value: { items: Job[]; next_cursor: string | null }) => {};
    const slow = new Promise<{ items: Job[]; next_cursor: string | null }>((resolve) => {
      answer = resolve;
    });
    const { router } = renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) =>
          request.query.get("status") === "failed" ? slow : { items: [], next_cursor: null },
      }),
    );
    await screen.findByText("No jobs yet");
    await act(() =>
      router.navigate({
        to: "/w/$workspaceId/settings/jobs",
        params: { workspaceId: WORKSPACE_ID },
        search: { status: "failed" },
      }),
    );
    expect(await screen.findByText("Loading ...")).toBeDefined();
    expect(screen.queryByText("No jobs match these filters")).toBeNull();
    await act(async () => answer({ items: [], next_cursor: null }));
    expect(await screen.findByText("No jobs match these filters")).toBeDefined();
  });

  it("carries the filters into a row's link, for the way back", async () => {
    renderApp(`${JOBS}?status=failed`, withJobs([job()]));
    const table = await screen.findByRole("table", { name: "Jobs" });
    expect(within(table).getByRole("link", { name: JOB_ID }).getAttribute("href")).toBe(
      `${JOB_PAGE}?status=failed`,
    );
  });

  it("asks once for a next page that fails, and Try again asks for that page", async () => {
    let failNext = true;
    const asked: (string | null)[] = [];
    renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) => {
          const cursor = request.query.get("cursor");
          asked.push(cursor);
          if (cursor === null) {
            return { items: [job()], next_cursor: "c2" };
          }
          return failNext
            ? slowFailure()
            : {
                items: [job({ id: "00000000-0000-4000-8000-000000000999" })],
                next_cursor: null,
              };
        },
      }),
    );
    // A table that fits its window loads the next page at once.
    await screen.findByText("What is shown may be out of date.");
    await act(() => new Promise((resolve) => setTimeout(resolve, 100)));
    expect(asked).toEqual([null, "c2"]);
    failNext = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findByText("2 jobs");
    expect(asked).toEqual([null, "c2", "c2"]);
  });

  it("polls while the only live job on the page is leased", async () => {
    fakeTimers();
    const { api } = renderApp(JOBS, withJobs([job({ status: "leased" })]));
    await screen.findByRole("table", { name: "Jobs" });
    expect(api.requestsTo("GET /jobs")).toHaveLength(1);
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(2);
  });

  it("does not read a list of two pages again by itself on the way back", async () => {
    fakeTimers();
    const asked: (string | null)[] = [];
    renderApp(JOBS, {
      ...withJob(job()),
      "GET /jobs": twoPagesOfJobs(asked),
    });
    await screen.findByRole("table", { name: "Jobs" });
    const scroller = await scrollToEnd("Jobs");
    await screen.findByText("51 jobs");
    scroller.scrollTop = 0;
    fireEvent.scroll(scroller);
    fireEvent.click(await screen.findByRole("link", { name: JOB_ID }));
    await screen.findByRole("link", { name: "All jobs" });
    // Past the time a read stays fresh, so only the rule of two pages keeps it from reading.
    await act(() => vi.advanceTimersByTimeAsync(6000));
    fireEvent.click(screen.getByRole("link", { name: "All jobs" }));
    await screen.findByText("51 jobs");
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(asked).toEqual([null, "c2"]);
  });

  it("does not read a list of two pages again by itself when the network returns", async () => {
    fakeTimers();
    const asked: (string | null)[] = [];
    renderApp(JOBS, routes({ "GET /jobs": twoPagesOfJobs(asked) }));
    await screen.findByRole("table", { name: "Jobs" });
    await scrollToEnd("Jobs");
    await screen.findByText("51 jobs");
    await act(() => vi.advanceTimersByTimeAsync(6000));
    act(() => onlineManager.setOnline(false));
    act(() => onlineManager.setOnline(true));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(asked).toEqual([null, "c2"]);
  });

  it("polls the first page every 2 s while a job on it is queued or leased", async () => {
    fakeTimers();
    let status: Job["status"] = "queued";
    const { api } = renderApp(
      JOBS,
      routes({
        "GET /jobs": () => ({ items: [job({ status })], next_cursor: null }),
      }),
    );
    const table = await screen.findByRole("table", { name: "Jobs" });
    expect(api.requestsTo("GET /jobs")).toHaveLength(1);
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(2);
    status = "succeeded";
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(3);
    await within(table).findByText("succeeded");
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(3);
  });

  it("moves focus to Refresh when a poll takes the focused row off the list", async () => {
    fakeTimers();
    let rows = [job({ status: "queued" })];
    renderApp(
      `${JOBS}?status=queued`,
      routes({ "GET /jobs": () => ({ items: rows, next_cursor: null }) }),
    );
    const table = await screen.findByRole("table", { name: "Jobs" });
    within(table).getByRole("link", { name: JOB_ID }).focus();
    rows = [job({ id: "00000000-0000-4000-8000-000000000a99", status: "queued" })];
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await waitFor(() => expect(within(table).queryByRole("link", { name: JOB_ID })).toBeNull());
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Refresh" }));
  });

  it("does not poll when every job on the page is finished", async () => {
    fakeTimers();
    const { api } = renderApp(JOBS, withJobs([job()]));
    await screen.findByRole("table", { name: "Jobs" });
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(1);
  });

  it("stops polling when a second page is loaded, so rows stay put", async () => {
    fakeTimers();
    const asked: (string | null)[] = [];
    renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) => {
          const cursor = request.query.get("cursor");
          asked.push(cursor);
          return cursor === null
            ? {
                items: Array.from({ length: 50 }, (_, index) =>
                  job({
                    id: `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`,
                    status: "queued",
                  }),
                ),
                next_cursor: "c2",
              }
            : { items: [job({ status: "failed" })], next_cursor: null };
        },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    expect(asked).toEqual([null]);
    const scroller = screen.getByRole("table", { name: "Jobs" }).parentElement as HTMLElement;
    scroller.scrollTop = 44 * 50;
    fireEvent.scroll(scroller);
    await waitFor(() => expect(asked).toEqual([null, "c2"]));
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(asked).toEqual([null, "c2"]);
  });

  it("stops polling when the read gives up, until Refresh", async () => {
    fakeTimers();
    let broken = false;
    const { api } = renderApp(
      JOBS,
      routes({
        "GET /jobs": () =>
          broken
            ? new ApiFailure(500, "internal", "broke")
            : { items: [job({ status: "queued" })], next_cursor: null },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    broken = true;
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("What is shown may be out of date.");
    const after = api.requestsTo("GET /jobs").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(after);
    broken = false;
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
    await act(() => vi.advanceTimersByTimeAsync(2000));
    expect(api.requestsTo("GET /jobs").length).toBeGreaterThan(after + 1);
  });

  it("does not poll while the tab is hidden", async () => {
    fakeTimers();
    const { api } = renderApp(JOBS, withJobs([job({ status: "leased" })]));
    await screen.findByRole("table", { name: "Jobs" });
    focusManager.setFocused(false);
    const before = api.requestsTo("GET /jobs").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs")).toHaveLength(before);
  });

  it("Refresh goes back to one page, read fresh, at the top", async () => {
    const asked: (string | null)[] = [];
    let reads = 0;
    renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) => {
          const cursor = request.query.get("cursor");
          asked.push(cursor);
          reads += 1;
          if (cursor === null) {
            return {
              items: Array.from({ length: 50 }, (_, index) =>
                job({
                  id: `00000000-0000-4000-8000-${String(index + reads * 1000).padStart(12, "0")}`,
                }),
              ),
              next_cursor: "c2",
            };
          }
          return { items: [job()], next_cursor: null };
        },
      }),
    );
    await screen.findByRole("table", { name: "Jobs" });
    const scroller = screen.getByRole("table", { name: "Jobs" }).parentElement as HTMLElement;
    scroller.scrollTop = 44 * 50;
    fireEvent.scroll(scroller);
    await waitFor(() => expect(asked).toEqual([null, "c2"]));
    await screen.findByText("51 jobs");
    expect(scroller.scrollTop).toBe(44 * 50);
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(asked).toEqual([null, "c2", null]));
    await waitFor(() => expect(screen.getByText("50 jobs loaded")).toBeDefined());
    await waitFor(() => expect(scroller.scrollTop).toBe(0));
  });

  it("repeats no row when a later page holds one seen before", async () => {
    renderApp(
      JOBS,
      routes({
        "GET /jobs": (request) =>
          request.query.get("cursor") === null
            ? { items: [job()], next_cursor: "c2" }
            : { items: [job()], next_cursor: null },
      }),
    );
    await waitFor(() => expect(screen.getByText("1 job")).toBeDefined());
    expect(screen.getAllByText(JOB_ID)).toHaveLength(1);
  });
});

describe("the page of one job", () => {
  it("shows the loading state until the job arrives", async () => {
    let answer = (_value: Job) => {};
    const gate = new Promise<Job>((resolve) => {
      answer = resolve;
    });
    renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => gate }));
    expect(await screen.findByText("Loading ...")).toBeDefined();
    await act(async () => answer(job()));
    expect(await screen.findByText("idem-1")).toBeDefined();
    expect(screen.queryByText("Loading ...")).toBeNull();
  });

  it("explains a 404 by compaction, with its request id and a way back", async () => {
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () => new ApiFailure(404, "not_found", "job not found"),
      }),
    );
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("Not found in this workspace")).toBeDefined();
    expect(within(alert).getByText(/compacted/)).toBeDefined();
    expect(within(alert).getByText("req-test")).toBeDefined();
    expect(screen.getByRole("link", { name: "All jobs" }).getAttribute("href")).toBe(JOBS);
  });

  it("does not ask the server about an id that cannot be one", async () => {
    // With a route the fake would record a read of this path instead of throwing.
    const { api } = renderApp(`${JOBS}/not-a-uuid`, withJob(job()));
    expect(await screen.findByText(/does not hold a job id/)).toBeDefined();
    expect(api.requestsTo("GET /jobs/{job_id}")).toEqual([]);
  });

  it("shows an error with a retry, and the job once it works", async () => {
    let calls = 0;
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broke") : job();
        },
      }),
    );
    const alert = await screen.findByRole("alert");
    fireEvent.click(within(alert).getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("idem-1")).toBeDefined();
  });

  it("hands Try again's focus to All jobs when the error goes away", async () => {
    let calls = 0;
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () => {
          calls += 1;
          return calls === 1 ? new ApiFailure(500, "internal", "broke") : job();
        },
      }),
    );
    const again = within(await screen.findByRole("alert")).getByRole("button", {
      name: "Try again",
    });
    again.focus();
    fireEvent.click(again);
    await screen.findByText("idem-1");
    expect(document.activeElement?.textContent).toBe("All jobs");
  });

  it("hands the stale note's Try again focus to All jobs", async () => {
    fakeTimers();
    let broken = false;
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () =>
          broken ? new ApiFailure(500, "internal", "broke") : job({ status: "queued" }),
      }),
    );
    await screen.findByText("idem-1");
    broken = true;
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("What is shown may be out of date.");
    broken = false;
    const again = screen.getByRole("button", { name: "Try again" });
    again.focus();
    fireEvent.click(again);
    await waitFor(() => expect(screen.queryByText("What is shown may be out of date.")).toBeNull());
    expect(document.activeElement?.textContent).toBe("All jobs");
  });

  it("keeps a job on screen with a note when a poll fails", async () => {
    fakeTimers();
    let broken = false;
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () =>
          broken ? new ApiFailure(500, "internal", "broke") : job({ status: "queued" }),
      }),
    );
    await screen.findByText("idem-1");
    broken = true;
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("What is shown may be out of date.");
    expect(screen.getByText("idem-1")).toBeDefined();
  });

  it("shows every fact of the job, and links its rule and experiment", async () => {
    renderApp(
      JOB_PAGE,
      withJob(
        job({
          kind: "run_experiment_target",
          status: "leased",
          attempts: 1,
          max_attempts: 5,
          priority: "backfill",
          rule_id: RULE_ID,
          experiment_id: EXPERIMENT_ID,
          usage: { prompt_tokens: 1234, completion_tokens: 56, llm_calls: 2 },
          locked_until: "2026-11-01T00:05:00.000000Z",
          first_leased_at: "2026-11-01T00:00:01.000000Z",
        }),
      ),
    );
    await screen.findByText("idem-1");
    const facts = screen
      .getByRole("heading", { name: "Job", level: 1 })
      .closest("main") as HTMLElement;
    expect(within(facts).getByText(JOB_ID)).toBeDefined();
    expect(within(facts).getByText("run_experiment_target")).toBeDefined();
    expect(within(facts).getByText("backfill")).toBeDefined();
    expect(within(facts).getByText("1 of 5")).toBeDefined();
    expect(within(facts).getByText("1,234")).toBeDefined();
    expect(within(facts).getByText("56")).toBeDefined();
    expect(within(facts).getByText("2")).toBeDefined();
    expect(within(facts).getByRole("link", { name: RULE_ID }).getAttribute("href")).toContain(
      `/rules/${RULE_ID}`,
    );
    expect(within(facts).getByRole("link", { name: EXPERIMENT_ID }).getAttribute("href")).toContain(
      `/experiments/${EXPERIMENT_ID}`,
    );
    expect(within(facts).getByText("A worker has this job.")).toBeDefined();
  });

  it("says a run time and a lease that are still ahead as ahead, never as just now", async () => {
    const ahead = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
    renderApp(
      JOB_PAGE,
      withJob(
        job({
          status: "leased",
          run_after: ahead(90),
          locked_until: ahead(5.5),
          finished_at: null,
        }),
      ),
    );
    await screen.findByText("idem-1");
    const fact = (label: string) => screen.getByText(label).closest("div")?.textContent;
    expect(fact("Run after")).toBe("Run afterin 1 h");
    expect(fact("Lease until")).toBe("Lease untilin 5 min");
  });

  it("shows last_error in accent when failed, and plainly otherwise", async () => {
    renderApp(JOB_PAGE, withJob(job({ status: "failed", last_error: "boom" })));
    const error = await screen.findByText("boom");
    expect(error.className).toContain("text-accent");
    expect(error.className).toContain("bg-soft");
  });

  it("announces a job that finishes while its page is open", async () => {
    fakeTimers();
    let current = job({ status: "queued", finished_at: null });
    renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => current }));
    await screen.findByText("Queued. A worker must be running to take this job.");
    expect(screen.queryByRole("alert")).toBeNull();
    current = job({ status: "failed", last_error: "exploded" });
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("exploded");
    expect(screen.getByText("This job failed.").tagName).toBe("OUTPUT");
    expect(within(screen.getByRole("alert")).getByText("exploded")).toBeDefined();
  });

  it("says a job succeeded in the live line too", async () => {
    renderApp(JOB_PAGE, withJob(job()));
    expect((await screen.findByText("This job succeeded.")).tagName).toBe("OUTPUT");
  });

  it("does not call a queued job's last error a failure", async () => {
    renderApp(JOB_PAGE, withJob(job({ status: "queued", last_error: "lease expired" })));
    const error = await screen.findByText("lease expired");
    expect(error.className).not.toContain("text-accent");
    expect(screen.getByText("Queued. A worker must be running to take this job.")).toBeDefined();
  });

  it("shows payload numbers exactly as stored, in the JSON viewer", async () => {
    const text = JSON.stringify(job()).replace(
      '"payload":{"run_id":"r1"}',
      '"payload":{"big":12345678901234567890}',
    );
    expect(text).toContain("12345678901234567890");
    renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => new RawBody(text) }));
    expect(await screen.findByText(/12345678901234567890/)).toBeDefined();
    expect(screen.getByRole("group", { name: "Payload" })).toBeDefined();
  });

  it("says there is no result yet instead of printing null", async () => {
    renderApp(JOB_PAGE, withJob(job({ status: "queued", result: null })));
    expect(await screen.findByText("No result yet.")).toBeDefined();
    expect(screen.queryByRole("group", { name: "Result" })).toBeNull();
  });

  it("says a finished job has no result, without promising one", async () => {
    renderApp(JOB_PAGE, withJob(job({ status: "failed", result: null })));
    expect(await screen.findByText("No result.")).toBeDefined();
    expect(screen.queryByText("No result yet.")).toBeNull();
  });

  it("folds a large payload to its first level", async () => {
    const big = Object.fromEntries(
      Array.from({ length: 300 }, (_, index) => [`field-${index}`, { nested: index }]),
    );
    renderApp(JOB_PAGE, withJob(job({ payload: big })));
    await screen.findByRole("group", { name: "Payload" });
    expect(screen.getAllByRole("button", { expanded: false }).length).toBeGreaterThan(10);
  });

  it("polls every 2 s while queued, showing attempts, and stops when finished", async () => {
    fakeTimers();
    let current = job({ status: "queued", attempts: 0 });
    const { api } = renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => current }));
    await screen.findByText("0 of 3");
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(1);
    current = job({ status: "leased", attempts: 1 });
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("1 of 3");
    expect(screen.getByText("A worker has this job.")).toBeDefined();
    current = job({ status: "failed", attempts: 3, last_error: "gave up" });
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("gave up");
    const after = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(after);
  });

  it("stops polling when a read of the job gives up, until Try again", async () => {
    fakeTimers();
    let broken = false;
    const { api } = renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () =>
          broken ? new ApiFailure(500, "internal", "broke") : job({ status: "queued" }),
      }),
    );
    await screen.findByRole("button", { name: "Cancel job" });
    broken = true;
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await screen.findByText("What is shown may be out of date.");
    const after = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(after);
  });

  it("does not poll while the tab is hidden", async () => {
    fakeTimers();
    const { api } = renderApp(JOB_PAGE, withJob(job({ status: "queued" })));
    await screen.findByText("idem-1");
    focusManager.setFocused(false);
    const before = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(before);
  });

  it("keeps the filters of the list on the way back", async () => {
    renderApp(`${JOB_PAGE}?status=failed`, withJob(job()));
    await screen.findByText("idem-1");
    expect(screen.getByRole("link", { name: "All jobs" }).getAttribute("href")).toBe(
      `${JOBS}?status=failed`,
    );
  });

  it("moves focus to All jobs when a poll takes away the focused action", async () => {
    fakeTimers();
    let current = job({ status: "queued", finished_at: null });
    renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => current }));
    (await screen.findByRole("button", { name: "Cancel job" })).focus();
    current = job({ status: "succeeded" });
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Cancel job" })).toBeNull());
    expect(document.activeElement?.textContent).toBe("All jobs");
  });

  it("closes the question when a poll finds the job past it, and hands focus on", async () => {
    fakeTimers();
    let current = job({ status: "queued", finished_at: null });
    renderApp(JOB_PAGE, routes({ "GET /jobs/{job_id}": () => current }));
    fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
    const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
    // A browser's showModal() does this: focus is inside the dialog when it goes away.
    within(dialog).getByRole("button", { name: "Cancel" }).focus();
    current = job({ status: "succeeded" });
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await waitFor(() => expect(dialog.isConnected).toBe(false));
    await screen.findByText("This job succeeded.");
    expect(document.activeElement?.textContent).toBe("All jobs");
  });

  it("keeps a 409 on screen though the job has moved on, and hands focus on", async () => {
    let current = job({ status: "queued", finished_at: null });
    renderApp(
      JOB_PAGE,
      routes({
        "GET /jobs/{job_id}": () => current,
        "POST /jobs/{job_id}/cancel": () => {
          current = job({ status: "succeeded" });
          return new ApiFailure(409, "conflict", "the job is finished");
        },
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
    const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel job" }));
    await within(dialog).findByText("the job is finished");
    await screen.findByText("This job succeeded.");
    expect(screen.getByRole("dialog", { name: "Cancel this job?" })).toBeDefined();
    within(dialog).getByRole("button", { name: "Cancel" }).focus();
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.activeElement?.textContent).toBe("All jobs");
  });

  describe("retrying", () => {
    it("offers Retry only on a failed or cancelled job", async () => {
      renderApp(JOB_PAGE, withJob(job({ status: "cancelled" })));
      expect(await screen.findByRole("button", { name: "Retry job" })).toBeDefined();
      expect(screen.queryByRole("button", { name: "Cancel job" })).toBeNull();
    });

    it("asks first, says it spends money, then retries and reads the job again", async () => {
      let current = job({ status: "failed", last_error: "boom" });
      const { api } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => current,
          "POST /jobs/{job_id}/retry": () => {
            current = job({ status: "queued", attempts: 3, max_attempts: 6 });
            return current;
          },
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      expect(within(dialog).getByText(/the provider charges for that/)).toBeDefined();
      within(dialog).getByRole("button", { name: "Retry job" }).focus();
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(api.requestsTo("POST /jobs/{job_id}/retry")[0]?.path).toBe(`/jobs/${JOB_ID}/retry`);
      expect(await screen.findByText("3 of 6")).toBeDefined();
      expect(screen.getByText("The job is queued again.")).toBeDefined();
      expect(document.activeElement?.textContent).toBe("All jobs");
    });

    it("shows a 409 in the dialog, offers no retry, and reads the job again", async () => {
      const { api } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => job({ status: "failed" }),
          "POST /jobs/{job_id}/retry": () =>
            new ApiFailure(409, "conflict", "the job's detail was compacted"),
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      const before = api.requestsTo("GET /jobs/{job_id}").length;
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      expect(await within(dialog).findByText("the job's detail was compacted")).toBeDefined();
      expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
      await waitFor(() =>
        expect(api.requestsTo("GET /jobs/{job_id}").length).toBeGreaterThan(before),
      );
    });

    it("stops saying a job is queued again once it has moved on", async () => {
      fakeTimers();
      let current = job({ status: "failed" });
      renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => current,
          "POST /jobs/{job_id}/retry": () => {
            current = job({ status: "queued" });
            return current;
          },
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      await screen.findByText("The job is queued again.");
      current = job({ status: "succeeded" });
      await act(() => vi.advanceTimersByTimeAsync(2000));
      await waitFor(() => expect(screen.queryByText("The job is queued again.")).toBeNull());
    });

    it("does not promise a retry of a job that an experiment owns", async () => {
      renderApp(JOB_PAGE, withJob(job({ status: "failed", experiment_id: EXPERIMENT_ID })));
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      expect(within(dialog).getByText(/retried through the experiment/)).toBeDefined();
      expect(within(dialog).queryByText(/an experiment target/)).toBeNull();
    });

    it("reads a list of two pages again on the way back, with the job's new status", async () => {
      let status: Job["status"] = "failed";
      const firstPages = () => api.requestsTo("GET /jobs").filter((r) => !r.query.get("cursor"));
      const { api } = renderApp(
        JOBS,
        routes({
          "GET /jobs": (request) =>
            request.query.get("cursor") === null
              ? {
                  items: [
                    job({ status, last_error: status === "failed" ? "boom" : undefined }),
                    ...Array.from({ length: 49 }, (_, index) =>
                      job({ id: `00000000-0000-4000-8000-${String(index).padStart(12, "0")}` }),
                    ),
                  ],
                  next_cursor: "c2",
                }
              : {
                  items: [job({ id: "00000000-0000-4000-8000-000000000999" })],
                  next_cursor: null,
                },
          "GET /jobs/{job_id}": () => job({ status }),
          "POST /jobs/{job_id}/retry": () => {
            status = "queued";
            return job({ status });
          },
        }),
      );
      const table = await screen.findByRole("table", { name: "Jobs" });
      const scroller = table.parentElement as HTMLElement;
      scroller.scrollTop = 44 * 50;
      fireEvent.scroll(scroller);
      await screen.findByText("51 jobs");
      expect(firstPages()).toHaveLength(1);
      scroller.scrollTop = 0;
      fireEvent.scroll(scroller);
      fireEvent.click(await within(table).findByRole("link", { name: JOB_ID }));
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      fireEvent.click(screen.getByRole("link", { name: "All jobs" }));
      const back = await screen.findByRole("table", { name: "Jobs" });
      await within(back).findByText("queued");
      expect(firstPages()).toHaveLength(2);
      expect(screen.queryByText("51 jobs")).toBeNull();
    });

    it("drops an old refusal when the dialog is opened again", async () => {
      renderApp(
        JOB_PAGE,
        withJob(job({ status: "failed" }), {
          "POST /jobs/{job_id}/retry": () => new ApiFailure(409, "conflict", "not retryable"),
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      await within(dialog).findByText("That conflicts with the current state");
      fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const again = await screen.findByRole("dialog", { name: "Retry this job?" });
      expect(within(again).queryByText("That conflicts with the current state")).toBeNull();
    });

    it("keeps the dialog open until the job has been read again", async () => {
      let answer = (_value: Job) => {};
      const slow = new Promise<Job>((resolve) => {
        answer = resolve;
      });
      let reads = 0;
      renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => {
            reads += 1;
            return reads === 1 ? job({ status: "failed" }) : slow;
          },
          "POST /jobs/{job_id}/retry": () => job({ status: "queued" }),
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      await waitFor(() => expect(reads).toBe(2));
      expect(screen.getByRole("dialog", { name: "Retry this job?" })).toBeDefined();
      await act(async () => answer(job({ status: "queued" })));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    });

    it("leaves a question about one job behind on another", async () => {
      const OTHER = "00000000-0000-4000-8000-000000000a22";
      const { router } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": (request) =>
            job({ id: request.path.split("/").at(-1), status: "failed" }),
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      await screen.findByRole("dialog", { name: "Retry this job?" });
      await act(() =>
        router.navigate({
          to: "/w/$workspaceId/settings/jobs/$jobId",
          params: { workspaceId: WORKSPACE_ID, jobId: OTHER },
          search: {},
        }),
      );
      await screen.findByText(OTHER);
      expect(screen.queryByRole("dialog")).toBeNull();
    });

    it("is not sent twice by a double press", async () => {
      let release = () => {};
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      let current = job({ status: "failed" });
      const { api } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => current,
          "POST /jobs/{job_id}/retry": async () => {
            await gate;
            current = job({ status: "queued" });
            return current;
          },
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Retry job" }));
      const dialog = await screen.findByRole("dialog", { name: "Retry this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Retry job" }));
      fireEvent.click(await within(dialog).findByRole("button", { name: "Retrying ..." }));
      await act(async () => release());
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(api.requestsTo("POST /jobs/{job_id}/retry")).toHaveLength(1);
    });
  });

  describe("cancelling", () => {
    it("offers Cancel only on a queued or leased job", async () => {
      renderApp(JOB_PAGE, withJob(job({ status: "leased" })));
      expect(await screen.findByRole("button", { name: "Cancel job" })).toBeDefined();
      expect(screen.queryByRole("button", { name: "Retry job" })).toBeNull();
    });

    it("says a cancelled job of an experiment cannot be retried here", async () => {
      renderApp(JOB_PAGE, withJob(job({ status: "queued" })));
      fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
      const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
      expect(within(dialog).getByText(/unless an experiment owns it/)).toBeDefined();
    });

    it("offers nothing on a job that succeeded", async () => {
      renderApp(JOB_PAGE, withJob(job()));
      await screen.findByText("idem-1");
      expect(screen.queryByRole("button", { name: "Cancel job" })).toBeNull();
      expect(screen.queryByRole("button", { name: "Retry job" })).toBeNull();
    });

    it("asks first, then cancels, and stops polling", async () => {
      fakeTimers();
      let current = job({ status: "queued" });
      const { api } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => current,
          "POST /jobs/{job_id}/cancel": () => {
            current = job({ status: "cancelled" });
            return current;
          },
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
      const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
      expect(within(dialog).getByText(/does not run/)).toBeDefined();
      fireEvent.click(within(dialog).getByRole("button", { name: "Cancel job" }));
      await screen.findByText("This job was cancelled.");
      expect(api.requestsTo("POST /jobs/{job_id}/cancel")[0]?.path).toBe(`/jobs/${JOB_ID}/cancel`);
      expect(await screen.findByRole("button", { name: "Retry job" })).toBeDefined();
      expect(screen.queryByRole("button", { name: "Cancel job" })).toBeNull();
      const after = api.requestsTo("GET /jobs/{job_id}").length;
      await act(() => vi.advanceTimersByTimeAsync(10_000));
      expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(after);
    });

    it("shows a 409 where the action was", async () => {
      renderApp(
        JOB_PAGE,
        withJob(job({ status: "queued" }), {
          "POST /jobs/{job_id}/cancel": () =>
            new ApiFailure(409, "conflict", "the job is finished"),
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
      const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Cancel job" }));
      expect(await within(dialog).findByText("the job is finished")).toBeDefined();
      expect(within(dialog).getByText("That conflicts with the current state")).toBeDefined();
    });

    it("keeps Cancel in the dialog from running twice while it is busy", async () => {
      let release = () => {};
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      const { api } = renderApp(
        JOB_PAGE,
        routes({
          "GET /jobs/{job_id}": () => job({ status: "queued" }),
          "POST /jobs/{job_id}/cancel": async () => {
            await gate;
            return job({ status: "cancelled" });
          },
        }),
      );
      fireEvent.click(await screen.findByRole("button", { name: "Cancel job" }));
      const dialog = await screen.findByRole("dialog", { name: "Cancel this job?" });
      fireEvent.click(within(dialog).getByRole("button", { name: "Cancel job" }));
      await within(dialog).findByRole("button", { name: "Cancelling ..." });
      fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
      expect(screen.getByRole("dialog", { name: "Cancel this job?" })).toBeDefined();
      await act(async () => release());
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(api.requestsTo("POST /jobs/{job_id}/cancel")).toHaveLength(1);
    });
  });
});
