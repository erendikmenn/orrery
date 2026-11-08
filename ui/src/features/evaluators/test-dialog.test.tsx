import { focusManager } from "@tanstack/react-query";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import type { components } from "../../api/schema.gen.ts";
import { ApiFailure, type FakeRoutes } from "../../test/fake-api.ts";
import {
  EVALUATOR_ID,
  codeEvaluator,
  credential,
  job,
  judge,
} from "../../test/evaluator-fixtures.ts";
import { WORKSPACE_ID, project, run, workspace } from "../../test/fixtures.ts";
import { MISSING } from "../../design/format.ts";
import { giveElementsASize } from "../../test/layout.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/evaluators/${EVALUATOR_ID}`;
const NEW_PAGE = `/w/${WORKSPACE_ID}/evaluators/new`;
const POST_TEST = "POST /evaluators/test";
type TestBody = components["schemas"]["EvaluatorTest"];

const aRun = run({
  id: "00000000-0000-4000-8000-0000000000f1",
  trace_id: "00000000-0000-4000-8000-0000000000f2",
  name: "answer",
});

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /projects": () => ({ items: [project()], next_cursor: null }),
    "GET /projects/{project_id}": () => project(),
    "GET /provider-credentials": () => ({ items: [credential()] }),
    "GET /evaluators/{evaluator_id}": () => judge(),
    "GET /evaluator-rules": () => ({ items: [], next_cursor: null }),
    "POST /runs/query": () => ({ items: [aRun], next_cursor: null }),
    ...extra,
  }) satisfies FakeRoutes;

let removeSize = () => {};

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
  removeSize = giveElementsASize(1000, 440);
});

afterEach(() => {
  focusManager.setFocused(undefined);
  vi.useRealTimers();
  removeSize();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function openTest() {
  fireEvent.click(await screen.findByRole("button", { name: "Test" }));
  return screen.findByRole("dialog", { name: "Test evaluator" });
}

async function pick(dialog: HTMLElement) {
  fireEvent.click(await within(dialog).findByRole("radio", { name: /answer/ }));
}

function done(fields: Parameters<typeof job>[0] = {}) {
  return job({
    status: "succeeded",
    result: {
      feedback: [
        { key: "correct", score: true, value: null, comment: "good reasoning", is_error: false },
      ],
    },
    ...fields,
  });
}

describe("the test action", () => {
  it("says a judge's test is charged, on the button that runs it", async () => {
    renderApp(PAGE, routes());
    const dialog = await openTest();
    expect(within(dialog).getByRole("button", { name: "Run test (spends money)" })).toBeTruthy();
    expect(within(dialog).getByText(/The provider charges/)).toBeTruthy();
  });

  it("does not say a code test is charged", async () => {
    renderApp(PAGE, routes({ "GET /evaluators/{evaluator_id}": () => codeEvaluator() }));
    const dialog = await openTest();
    expect(within(dialog).getByRole("button", { name: "Run test" })).toBeTruthy();
    expect(within(dialog).queryByText(/spends money/)).toBeNull();
  });

  it("paints a picked run in ink, not in the browser's colour or in accent", async () => {
    renderApp(PAGE, routes());
    const dialog = await openTest();
    const radio = await within(dialog).findByRole("radio", { name: /answer/ });
    expect(radio.classList.contains("accent-ink")).toBe(true);
  });

  it("does nothing until a run is picked", async () => {
    const { api } = renderApp(PAGE, routes({ [POST_TEST]: () => done() }));
    const dialog = await openTest();
    const errors: unknown[] = [];
    const onError = (event: ErrorEvent) => {
      errors.push(event.error);
      event.preventDefault();
    };
    window.addEventListener("error", onError);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    window.removeEventListener("error", onError);
    expect(errors).toEqual([]);
    expect(api.requestsTo(POST_TEST)).toHaveLength(0);
    expect(within(dialog).getByText("Pick a run to test on.")).toBeTruthy();
  });

  it("calls testEvaluator with the picked run and shows what would be written", async () => {
    const { api } = renderApp(PAGE, routes({ [POST_TEST]: () => done() }));
    const dialog = await openTest();
    await pick(dialog);
    expect(within(dialog).getByText(/Testing on/)).toBeTruthy();

    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    expect(await within(dialog).findByText("good reasoning")).toBeTruthy();
    expect(within(dialog).getByText("correct")).toBeTruthy();
    expect(within(dialog).getByText("true")).toBeTruthy();
    expect(within(dialog).getByText(/Nothing was stored as feedback/)).toBeTruthy();
    const body = api.requestsTo(POST_TEST)[0]?.body as TestBody;
    expect(body).toEqual({
      evaluator_id: EVALUATOR_ID,
      run_id: aRun.id,
      trace_id: aRun.trace_id,
      wait_seconds: 30,
    });
  });

  it("shows a judge's tokens as data, and no tokens for a job that called no model", async () => {
    renderApp(
      PAGE,
      routes({
        [POST_TEST]: () =>
          done({ usage: { prompt_tokens: 1200, completion_tokens: 80, llm_calls: 1 } }),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    const note = await within(dialog).findByText(/Nothing was stored as feedback/);
    expect(note.textContent).toContain("Tokens: 1,200 in, 80 out.");
    expect(within(note).getByText("1,200").classList.contains("font-mono")).toBe(true);
    expect(within(note).getByText("80").classList.contains("font-mono")).toBe(true);
  });

  it("names a run that has no name by its id, as data", async () => {
    const nameless = run({ id: "00000000-0000-4000-8000-0000000000f7", name: null as never });
    renderApp(
      PAGE,
      routes({ "POST /runs/query": () => ({ items: [nameless], next_cursor: null }) }),
    );
    const dialog = await openTest();
    const radio = await within(dialog).findByRole("radio");
    expect(
      within(radio.closest("label") as HTMLElement)
        .getByText(nameless.id)
        .classList.contains("font-mono"),
    ).toBe(true);

    fireEvent.click(radio);
    const line = within(dialog).getByText(/Testing on/);
    expect(within(line).getByText(nameless.id).classList.contains("font-mono")).toBe(true);
  });

  it("shows an evaluator error as an error, in the entry it belongs to", async () => {
    renderApp(
      PAGE,
      routes({
        [POST_TEST]: () =>
          done({
            result: {
              feedback: [{ key: "correct", comment: "no such variable", is_error: true }],
            },
          }),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    expect(await within(dialog).findByText("evaluator error")).toBeTruthy();
    expect(within(dialog).getByText("no such variable")).toBeTruthy();
  });

  it("says when the evaluator returned nothing", async () => {
    renderApp(PAGE, routes({ [POST_TEST]: () => done({ result: { feedback: [] } }) }));
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    expect(await within(dialog).findByText("The evaluator returned no feedback.")).toBeTruthy();
  });

  it("does not break on a result in a shape it does not know", async () => {
    renderApp(PAGE, routes({ [POST_TEST]: () => done({ result: { feedback: "text" } }) }));
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    expect(await within(dialog).findByText("The evaluator returned no feedback.")).toBeTruthy();
  });

  it("shows a failed job's reason in accent as an alert", async () => {
    renderApp(
      PAGE,
      routes({ [POST_TEST]: () => job({ status: "failed", last_error: "worker said no" }) }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    expect(await within(dialog).findByRole("alert")).toBeTruthy();
    expect(within(dialog).getByText("worker said no")).toBeTruthy();
  });

  it("says a run the server cannot find, where the action was, and stays open", async () => {
    renderApp(
      PAGE,
      routes({ [POST_TEST]: () => new ApiFailure(404, "not_found", "run not found") }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    expect(await within(dialog).findByText("run not found")).toBeTruthy();
    expect(within(dialog).getByText(/Request id/)).toBeTruthy();
  });

  it("does not offer Try again on a judge's failed test: only the button that says it is charged", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ [POST_TEST]: () => new ApiFailure(500, "internal", "broken") }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    await within(dialog).findByText(/Request id/);
    expect(within(dialog).queryByRole("button", { name: "Try again" })).toBeNull();
    const button = within(dialog).getByRole("button", { name: "Run test (spends money)" });
    fireEvent.click(button);
    await waitFor(() => expect(api.requestsTo(POST_TEST)).toHaveLength(2));
  });

  it("offers Try again on a code test, which costs nothing", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /evaluators/{evaluator_id}": () => codeEvaluator(),
        [POST_TEST]: () => new ApiFailure(500, "internal", "broken"),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    fireEvent.click(await within(dialog).findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(api.requestsTo(POST_TEST)).toHaveLength(2));
  });

  it("while a test job waits: Queued says a worker is needed, Running does not, then polls to the result", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let reads = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [POST_TEST]: () => job({ status: "queued" }),
        "GET /jobs/{job_id}": () => {
          reads += 1;
          return reads === 1 ? job({ status: "leased", attempts: 1 }) : done();
        },
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    await within(dialog).findByText(/Queued. A worker must be running/);
    const button = within(dialog).getByRole("button", { name: "Testing ..." });
    expect(button.getAttribute("aria-disabled")).toBe("true");

    await act(() => vi.advanceTimersByTimeAsync(2000));
    await within(dialog).findByText("Running.");
    await act(() => vi.advanceTimersByTimeAsync(2000));
    await within(dialog).findByText("good reasoning");

    const finished = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(finished);
  });

  it("does not poll while the tab is hidden", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      PAGE,
      routes({
        [POST_TEST]: () => job({ status: "queued" }),
        "GET /jobs/{job_id}": () => job({ status: "queued" }),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText(/Queued. A worker must be running/);

    focusManager.setFocused(false);
    const before = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(before);
  });

  it("keeps showing a job that could not be read again, and offers Try again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      PAGE,
      routes({
        [POST_TEST]: () => job({ status: "queued" }),
        "GET /jobs/{job_id}": () => new ApiFailure(500, "internal", "broken"),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText(/Queued. A worker must be running/);

    await act(() => vi.advanceTimersByTimeAsync(2000));
    await within(dialog).findByText(/may be out of date/);
    expect(within(dialog).getByText(/Queued. A worker must be running/)).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Try again" })).toBeTruthy();
    const after = api.requestsTo("GET /jobs/{job_id}").length;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(api.requestsTo("GET /jobs/{job_id}")).toHaveLength(after);
  });

  it("hands the test back when the job can no longer be read", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { api } = renderApp(
      PAGE,
      routes({
        [POST_TEST]: () => job({ status: "queued" }),
        "GET /jobs/{job_id}": () => new ApiFailure(404, "not_found", "job not found"),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText(/Queued. A worker must be running/);

    await act(() => vi.advanceTimersByTimeAsync(2000));
    await within(dialog).findByText(/may be out of date/);
    const button = within(dialog).getByRole("button", { name: "Run test (spends money)" });
    expect(button.getAttribute("aria-disabled")).toBe("false");
    fireEvent.click(button);
    await waitFor(() => expect(api.requestsTo(POST_TEST)).toHaveLength(2));
  });

  it("offers Close once the request is back, and asks to wait while it is on its way", async () => {
    let answer: (reply: ReturnType<typeof done>) => void = () => {};
    renderApp(
      PAGE,
      routes({
        [POST_TEST]: () =>
          new Promise<ReturnType<typeof done>>((resolve) => {
            answer = resolve;
          }),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));

    await within(dialog).findByText(/Waiting up to 30 s/);
    const close = within(dialog).getByRole("button", { name: "Close" });
    expect(close.getAttribute("aria-disabled")).toBe("true");
    answer(done());
    await within(dialog).findByText("good reasoning");
    expect(close.getAttribute("aria-disabled")).toBe("false");
  });

  it("reads runs from the current project, roots first; Every run widens it, search narrows it", async () => {
    const { api } = renderApp(PAGE, routes());
    const dialog = await openTest();
    await within(dialog).findByRole("radio", { name: /answer/ });
    const first = api.requestsTo("POST /runs/query")[0]?.body as Record<string, unknown>;
    expect(first).toMatchObject({
      project_ids: [project().id],
      root_only: true,
      limit: 50,
    });

    fireEvent.click(within(dialog).getByRole("button", { name: "Every run" }));
    fireEvent.change(within(dialog).getByRole("searchbox"), { target: { value: "needle" } });
    await waitFor(() => {
      const last = api.requestsTo("POST /runs/query").at(-1)?.body as Record<string, unknown>;
      expect(last).toMatchObject({ root_only: false, search: "needle" });
    });
  });

  it("says when nothing matches, and offers no result to a run that is not there", async () => {
    renderApp(PAGE, routes({ "POST /runs/query": () => ({ items: [], next_cursor: null }) }));
    const dialog = await openTest();
    expect(await within(dialog).findByText("No run matches")).toBeTruthy();
    expect(within(dialog).getByText("Pick a run to test on.")).toBeTruthy();
  });

  it("offers Clear filters when a filter is why nothing matches, and hands focus on", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "POST /runs/query": ({ body }) => {
          const { search } = body as { search: string | null };
          return search === null
            ? { items: [aRun], next_cursor: null }
            : { items: [], next_cursor: null };
        },
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByRole("radio", { name: /answer/ });
    expect(within(dialog).queryByRole("button", { name: "Clear filters" })).toBeNull();

    fireEvent.change(within(dialog).getByRole("searchbox"), { target: { value: "needle" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Every run" }));
    const clear = await within(dialog).findByRole("button", { name: "Clear filters" });

    fireEvent.click(clear);
    expect(await within(dialog).findByRole("radio", { name: /answer/ })).toBeTruthy();
    expect((within(dialog).getByRole("searchbox") as HTMLInputElement).value).toBe("");
    expect(document.activeElement).toBe(within(dialog).getByRole("searchbox"));
    // The cleared search is not sent again with the other filters already gone.
    const bodies = api.requestsTo("POST /runs/query").map((request) => request.body);
    expect(bodies).not.toContainEqual(
      expect.objectContaining({ search: "needle", root_only: true }),
    );
  });

  it("offers no Clear filters when nothing is filtered", async () => {
    renderApp(PAGE, routes({ "POST /runs/query": () => ({ items: [], next_cursor: null }) }));
    const dialog = await openTest();
    await within(dialog).findByText("No run matches");
    expect(within(dialog).queryByRole("button", { name: "Clear filters" })).toBeNull();
  });

  it("hands focus to the first new run when Load more goes away with the last page", async () => {
    const second = run({ id: "00000000-0000-4000-8000-0000000000f3", name: "next page" });
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": ({ body }) =>
          (body as { cursor: string | null }).cursor === null
            ? { items: [aRun], next_cursor: "page-2" }
            : { items: [second], next_cursor: null },
      }),
    );
    const dialog = await openTest();
    const more = await within(dialog).findByRole("button", { name: "Load more" });
    more.focus();
    fireEvent.click(more);

    const radio = await within(dialog).findByRole("radio", { name: /next page/ });
    expect(within(dialog).queryByRole("button", { name: "Load more" })).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(radio));
  });

  it("keeps focus on Load more while there are more pages", async () => {
    const second = run({ id: "00000000-0000-4000-8000-0000000000f3", name: "next page" });
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": ({ body }) =>
          (body as { cursor: string | null }).cursor === null
            ? { items: [aRun], next_cursor: "page-2" }
            : { items: [second], next_cursor: "page-3" },
      }),
    );
    const dialog = await openTest();
    const more = await within(dialog).findByRole("button", { name: "Load more" });
    more.focus();
    fireEvent.click(more);

    await within(dialog).findByRole("radio", { name: /next page/ });
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(document.activeElement).toBe(within(dialog).getByRole("button", { name: "Load more" }));
  });

  it("says how many runs are loaded, in a region already on the page", async () => {
    let answer: (reply: { items: (typeof aRun)[]; next_cursor: string | null }) => void = () => {};
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByText("Loading ...");
    const regions = Array.from(dialog.querySelectorAll("output"));

    answer({ items: [aRun], next_cursor: "page-2" });

    const count = await within(dialog).findByText(/loaded/);
    expect(count.textContent).toBe("1 loaded, more to load");
    expect(regions).toContain(count.closest("output"));
  });

  it("announces that no run matches, from a region already on the page", async () => {
    let answer: (reply: { items: never[]; next_cursor: null }) => void = () => {};
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": () =>
          new Promise((resolve) => {
            answer = resolve;
          }),
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByText("Loading ...");
    const regions = Array.from(dialog.querySelectorAll("output"));

    answer({ items: [], next_cursor: null });

    const message = await within(dialog).findByText("No run matches");
    expect(regions).toContain(message.closest("output"));
  });

  describe("the run picker's reads", () => {
    const second = run({ id: "00000000-0000-4000-8000-0000000000f3", name: "next page" });
    type QueryBody = {
      cursor: string | null;
      project_ids: string[];
      sort: unknown;
      time_range: { from: string; to: string };
    };
    const bodies = (api: ReturnType<typeof renderApp>["api"]) =>
      api.requestsTo("POST /runs/query").map((request) => request.body as QueryBody);
    const paged = {
      "POST /runs/query": ({ body }: { body: unknown }) =>
        (body as QueryBody).cursor === null
          ? { items: [aRun], next_cursor: "page-2" }
          : { items: [aRun, second], next_cursor: null },
    } satisfies FakeRoutes;

    it("asks for the newest first, and for the next page by its cursor in the same window", async () => {
      const { api } = renderApp(PAGE, routes(paged));
      const dialog = await openTest();
      fireEvent.click(await within(dialog).findByRole("button", { name: "Load more" }));
      await within(dialog).findByRole("radio", { name: /next page/ });

      const [first, next] = bodies(api);
      expect(first?.sort).toEqual({ field: "start_time", direction: "desc" });
      expect(first?.cursor).toBeNull();
      expect(next?.cursor).toBe("page-2");
      expect(next?.time_range).toEqual(first?.time_range);
    });

    it("lists a run once when the next page repeats it", async () => {
      renderApp(PAGE, routes(paged));
      const dialog = await openTest();
      fireEvent.click(await within(dialog).findByRole("button", { name: "Load more" }));
      await within(dialog).findByRole("radio", { name: /next page/ });
      expect(within(dialog).getAllByRole("radio")).toHaveLength(2);
    });

    it("reads the project chosen, not only the current one", async () => {
      const other = project("00000000-0000-4000-8000-0000000000f9", "other");
      const { api } = renderApp(
        PAGE,
        routes({ "GET /projects": () => ({ items: [project(), other], next_cursor: null }) }),
      );
      const dialog = await openTest();
      await within(dialog).findByRole("radio", { name: /answer/ });
      await within(dialog).findByRole("option", { name: "other" });

      fireEvent.change(within(dialog).getByLabelText("Project"), { target: { value: other.id } });
      await waitFor(() => expect(bodies(api).at(-1)?.project_ids).toEqual([other.id]));
    });

    it("reads the range chosen", async () => {
      const { api } = renderApp(PAGE, routes());
      const dialog = await openTest();
      await within(dialog).findByRole("radio", { name: /answer/ });

      fireEvent.change(within(dialog).getByLabelText("Range"), { target: { value: "7d" } });
      await waitFor(() => {
        const window = bodies(api).at(-1)?.time_range;
        expect(new Date(window?.to ?? 0).getTime() - new Date(window?.from ?? 0).getTime()).toBe(
          604_800_000,
        );
      });
    });

    it("keeps the rows and says they may be stale when the next page fails", async () => {
      const { api } = renderApp(
        PAGE,
        routes({
          "POST /runs/query": ({ body }) =>
            (body as QueryBody).cursor === null
              ? { items: [aRun], next_cursor: "page-2" }
              : new ApiFailure(500, "internal", "broken"),
        }),
      );
      const dialog = await openTest();
      fireEvent.click(await within(dialog).findByRole("button", { name: "Load more" }));

      expect(await within(dialog).findByText(/may be out of date/)).toBeTruthy();
      expect(within(dialog).getByRole("radio", { name: /answer/ })).toBeTruthy();
      expect(api.requestsTo("POST /runs/query")).toHaveLength(2);
    });
  });

  it("does not show the old result while a new test runs", async () => {
    let held = false;
    renderApp(
      PAGE,
      routes({
        [POST_TEST]: () => (held ? new Promise(() => {}) : done()),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText("good reasoning");

    held = true;
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText(/Waiting up to 30 s/);
    expect(within(dialog).queryByText("good reasoning")).toBeNull();
  });

  it("sends a test once, however often it is pressed while on its way", async () => {
    const { api } = renderApp(PAGE, routes({ [POST_TEST]: () => new Promise(() => {}) }));
    const dialog = await openTest();
    await pick(dialog);
    const button = within(dialog).getByRole("button", { name: /Run test/ });
    fireEvent.click(button);
    await within(dialog).findByText(/Waiting up to 30 s/);

    fireEvent.click(button);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(api.requestsTo(POST_TEST)).toHaveLength(1);
  });

  it("cannot be dismissed while the request is on its way", async () => {
    renderApp(PAGE, routes({ [POST_TEST]: () => new Promise(() => {}) }));
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText(/Waiting up to 30 s/);

    const allowed = fireEvent(dialog, new Event("cancel", { cancelable: true }));
    expect(allowed).toBe(false);
  });

  it("shows a score that is null as missing, not as zero", async () => {
    renderApp(
      PAGE,
      routes({
        [POST_TEST]: () =>
          done({ result: { feedback: [{ key: "correct", score: null, is_error: false }] } }),
      }),
    );
    const dialog = await openTest();
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    const key = await within(dialog).findByText("correct");
    const entry = key.closest("li") as HTMLElement;
    expect(within(entry).getByText(MISSING)).toBeTruthy();
    expect(within(entry).queryByText("0")).toBeNull();
  });

  it("does not take focus from a later change once a press of Load more has finished", async () => {
    const second = run({ id: "00000000-0000-4000-8000-0000000000f3", name: "next page" });
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": ({ body }) => {
          const { cursor, root_only: rootOnly } = body as {
            cursor: string | null;
            root_only: boolean;
          };
          if (!rootOnly) {
            return { items: [second], next_cursor: null };
          }
          return cursor === null
            ? { items: [aRun], next_cursor: "page-2" }
            : { items: [second], next_cursor: "page-3" };
        },
      }),
    );
    const dialog = await openTest();
    fireEvent.click(await within(dialog).findByRole("button", { name: "Load more" }));
    await within(dialog).findByRole("radio", { name: /next page/ });

    const everyRun = within(dialog).getByRole("button", { name: "Every run" });
    everyRun.focus();
    fireEvent.click(everyRun);
    await waitFor(() =>
      expect(within(dialog).queryByRole("button", { name: "Load more" })).toBeNull(),
    );
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(document.activeElement).toBe(everyRun);
  });

  it("says when the runs could not be read", async () => {
    renderApp(
      PAGE,
      routes({ "POST /runs/query": () => new ApiFailure(500, "internal", "broken") }),
    );
    const dialog = await openTest();
    expect(await within(dialog).findByText(/Something went wrong in orrery/)).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("says when the current project cannot be read, instead of loading for ever, and retries", async () => {
    let failing = true;
    renderApp(
      PAGE,
      routes({
        "GET /projects": () =>
          failing
            ? new ApiFailure(500, "internal", "broken")
            : { items: [project()], next_cursor: null },
      }),
    );
    const dialog = await openTest();
    expect((await within(dialog).findByRole("alert")).textContent).toContain("Request id");
    expect(within(dialog).queryByText("Loading ...")).toBeNull();

    failing = false;
    fireEvent.click(within(dialog).getByRole("button", { name: "Try again" }));
    expect(await within(dialog).findByRole("radio", { name: /answer/ })).toBeTruthy();
    expect(within(dialog).queryByRole("alert")).toBeNull();
  });

  it("says when the list of projects cannot be read, and still lists the current project's runs", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /projects": ({ query }) =>
          query.get("limit") === "200"
            ? new ApiFailure(500, "internal", "broken")
            : { items: [project()], next_cursor: null },
      }),
    );
    const dialog = await openTest();
    expect((await within(dialog).findByRole("alert")).textContent).toContain("Request id");
    expect(await within(dialog).findByRole("radio", { name: /answer/ })).toBeTruthy();
  });

  it("keeps the rows on screen while a filter changes, and says when it has an answer", async () => {
    let held = false;
    let answer: (reply: { items: never[]; next_cursor: null }) => void = () => {};
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": () =>
          held
            ? new Promise((resolve) => {
                answer = resolve;
              })
            : { items: [aRun], next_cursor: null },
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByRole("radio", { name: /answer/ });

    held = true;
    fireEvent.click(within(dialog).getByRole("button", { name: "Every run" }));
    await waitFor(() =>
      expect(
        within(dialog).getByRole("button", { name: "Every run" }).getAttribute("aria-pressed"),
      ).toBe("true"),
    );
    expect(within(dialog).getByRole("radio", { name: /answer/ })).toBeTruthy();
    expect(within(dialog).queryByText("Loading ...")).toBeNull();

    answer({ items: [], next_cursor: null });
    expect(await within(dialog).findByText("No run matches")).toBeTruthy();
    expect(within(dialog).queryByRole("radio")).toBeNull();
  });

  it("waits for the answer before saying again that nothing matches", async () => {
    let held = false;
    renderApp(
      PAGE,
      routes({
        "POST /runs/query": () => (held ? new Promise(() => {}) : { items: [], next_cursor: null }),
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByText("No run matches");

    held = true;
    fireEvent.click(within(dialog).getByRole("button", { name: "Every run" }));
    expect(await within(dialog).findByText("Loading ...")).toBeTruthy();
    expect(within(dialog).queryByText("No run matches")).toBeNull();
  });

  it("drops the rows of another project at once, while the next project is read", async () => {
    const other = project("00000000-0000-4000-8000-0000000000f9", "other");
    let held = false;
    renderApp(
      PAGE,
      routes({
        "GET /projects": () => ({ items: [project(), other], next_cursor: null }),
        "POST /runs/query": () =>
          held ? new Promise(() => {}) : { items: [aRun], next_cursor: null },
      }),
    );
    const dialog = await openTest();
    await within(dialog).findByRole("radio", { name: /answer/ });

    held = true;
    fireEvent.change(within(dialog).getByLabelText("Project"), { target: { value: other.id } });
    expect(await within(dialog).findByText("Loading ...")).toBeTruthy();
    expect(within(dialog).queryByRole("radio")).toBeNull();
  });

  it("from the form, tests the definition as typed and stores nothing", async () => {
    const { api } = renderApp(
      NEW_PAGE,
      routes({ [POST_TEST]: () => done(), "POST /evaluators": () => judge() }),
    );
    await screen.findByRole("form", { name: "Create evaluator" });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "draft" } });
    fireEvent.change(screen.getByLabelText("Content of message 1"), { target: { value: "typed" } });
    fireEvent.change(screen.getByLabelText("Model"), { target: { value: "m" } });
    fireEvent.click(screen.getByRole("button", { name: "Test this definition" }));

    const dialog = await screen.findByRole("dialog", { name: "Test evaluator" });
    await pick(dialog);
    fireEvent.click(within(dialog).getByRole("button", { name: /Run test/ }));
    await within(dialog).findByText("good reasoning");

    expect(api.requestsTo("POST /evaluators")).toHaveLength(0);
    const body = api.requestsTo(POST_TEST)[0]?.body as TestBody;
    expect(body.evaluator_id).toBeUndefined();
    expect(body.evaluator).toMatchObject({
      name: "draft",
      kind: "llm_judge",
      config: { model: "m", messages: [{ role: "user", content: "typed" }] },
    });
    expect(body.wait_seconds).toBe(30);
  });

  it("does not open the test on text the server would never be asked to read", async () => {
    renderApp(NEW_PAGE, routes());
    await screen.findByRole("form", { name: "Create evaluator" });
    fireEvent.change(screen.getByLabelText("Output schema"), { target: { value: "{nope" } });
    fireEvent.click(screen.getByRole("button", { name: "Test this definition" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.queryByRole("dialog", { name: "Test evaluator" })).toBeNull();
  });
});
