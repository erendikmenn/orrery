import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { clearApiKey } from "../../api/auth.ts";
import { ApiFailure, type FakeRoutes, RawReply } from "../../test/fake-api.ts";
import { WORKSPACE_ID, run, workspace } from "../../test/fixtures.ts";
import {
  ITEM_ID,
  OTHER_ITEM_ID,
  QUEUE_ID,
  RUN_ID,
  TRACE_ID,
  feedbackConfig,
  queue,
  rubricItem,
  runDetail,
  runItem,
  threadItem,
} from "../../test/queue-fixtures.ts";
import { renderApp } from "../../test/render-app.tsx";

const PAGE = `/w/${WORKSPACE_ID}/queues/${QUEUE_ID}/review`;
const DATASET_ID = "00000000-0000-4000-8000-0000000000f7";

const RUBRIC = [
  rubricItem({ feedback_key: "quality", is_required: true, description: "How good was it?" }),
  rubricItem({ feedback_key: "tone" }),
  rubricItem({ feedback_key: "note" }),
];

const CONFIGS = [
  feedbackConfig("quality", { type: "continuous", min: 0, max: 1 }),
  feedbackConfig("tone", {
    type: "categorical",
    categories: [
      { value: 0, label: "rude" },
      { value: 1, label: "polite" },
    ],
  }),
  feedbackConfig("note", { type: "freeform" }),
];

const SUBMIT = "POST /annotation-queues/{queue_id}/items/{item_id}/submit";
const NEXT = "POST /annotation-queues/{queue_id}/items/next";

const routes = (extra: FakeRoutes = {}) =>
  ({
    "GET /workspaces": () => ({ items: [workspace()] }),
    "GET /datasets": () => ({
      items: [{ id: DATASET_ID, name: "golden" } as never],
      next_cursor: null,
    }),
    "GET /feedback-configs": () => ({ items: CONFIGS }),
    "GET /annotation-queues/{queue_id}": () => queue({ rubric_items: RUBRIC }),
    [NEXT]: () => runItem({ reserved_until: "2099-01-01T10:11:12Z" }),
    [SUBMIT]: () => ({ item: runItem({ status: "completed" }), feedback: [] }),
    "GET /runs/{run_id}": () => runDetail(),
    ...extra,
  }) satisfies FakeRoutes;

const quality = () => screen.findByLabelText("Score (0 to 1)");
const submitButton = () => screen.getByRole("button", { name: "Submit" });

beforeEach(() => {
  clearApiKey();
  window.localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("polling a target", () => {
  const THREAD = "GET /projects/{project_id}/threads/{thread_id}";
  const summary = {
    thread_id: "support-thread-1",
    project_id: "p",
    turn_count: 1,
    rootless_turn_count: 0,
    error_count: 0,
    rootless_error_turn_count: 0,
    first_start_time: "2026-11-01T00:00:00Z",
    last_start_time: "2026-11-01T00:00:00Z",
  };
  const pollTick = () => act(() => vi.advanceTimersByTimeAsync(5000));
  const startClock = () =>
    vi.useFakeTimers({
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("reads an open run again, and stops when it ends", async () => {
    startClock();
    let open = true;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          open ? runDetail({ status: "pending", end_time: null }) : runDetail(),
      }),
    );
    await screen.findByText("running");
    await pollTick();
    await waitFor(() => expect(api.requestsTo("GET /runs/{run_id}").length).toBeGreaterThan(1));
    open = false;
    await pollTick();
    await screen.findByText("ok");
    const reads = api.requestsTo("GET /runs/{run_id}").length;
    await pollTick();
    await pollTick();
    expect(api.requestsTo("GET /runs/{run_id}").length).toBe(reads);
  });

  it("does not read a closed run again", async () => {
    startClock();
    const { api } = renderApp(PAGE, routes());
    await screen.findByText("ok");
    await pollTick();
    await pollTick();
    expect(api.requestsTo("GET /runs/{run_id}")).toHaveLength(1);
  });

  it("stops reading an open run once it is gone", async () => {
    startClock();
    let gone = false;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          gone
            ? new ApiFailure(404, "not_found", "run is gone")
            : runDetail({ status: "pending", end_time: null }),
      }),
    );
    await screen.findByText("running");
    gone = true;
    await pollTick();
    await screen.findByText(/may be out of date/);
    const reads = api.requestsTo("GET /runs/{run_id}").length;
    await pollTick();
    await pollTick();
    expect(api.requestsTo("GET /runs/{run_id}").length).toBe(reads);
  });

  it("reads a thread again while its latest turn runs, and stops when it ends", async () => {
    startClock();
    let turn = run({ status: "pending", end_time: null });
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        [THREAD]: () => ({
          thread: summary,
          turns: [turn],
          rootless_traces: [],
          next_cursor: null,
        }),
      }),
    );
    await screen.findByText("running");
    await waitFor(() => expect(api.requestsTo(THREAD)).toHaveLength(1));
    await pollTick();
    await waitFor(() => expect(api.requestsTo(THREAD).length).toBeGreaterThan(1));
    turn = run({ status: "success" });
    await pollTick();
    await screen.findByText("ok");
    const reads = api.requestsTo(THREAD).length;
    await pollTick();
    await pollTick();
    expect(api.requestsTo(THREAD).length).toBe(reads);
  });

  it("does not read a thread whose latest turn has ended", async () => {
    startClock();
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        [THREAD]: () => ({
          thread: summary,
          turns: [run({ status: "success" })],
          rootless_traces: [],
          next_cursor: null,
        }),
      }),
    );
    await screen.findByText("ok");
    await pollTick();
    await pollTick();
    expect(api.requestsTo(THREAD)).toHaveLength(1);
  });

  it("stops reading a running thread once it is gone", async () => {
    startClock();
    let gone = false;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        [THREAD]: () =>
          gone
            ? new ApiFailure(404, "not_found", "thread is gone")
            : {
                thread: summary,
                turns: [run({ status: "pending", end_time: null })],
                rootless_traces: [],
                next_cursor: null,
              },
      }),
    );
    await screen.findByText("running");
    gone = true;
    await pollTick();
    await screen.findByText(/may be out of date/);
    const reads = api.requestsTo(THREAD).length;
    await pollTick();
    await pollTick();
    expect(api.requestsTo(THREAD).length).toBe(reads);
  });

  it("reads only the last loaded page of a running thread", async () => {
    startClock();
    let page = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        [THREAD]: (request) => {
          page += 1;
          return request.query.get("cursor") === null
            ? {
                thread: summary,
                turns: [run({ name: "first turn" })],
                rootless_traces: [],
                next_cursor: "more",
              }
            : {
                thread: summary,
                turns: [run({ name: "last turn", status: "pending", end_time: null })],
                rootless_traces: [],
                next_cursor: null,
              };
        },
      }),
    );
    await screen.findByText("first turn");
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await screen.findByText("last turn");
    const firstPageReads = () =>
      api.requestsTo(THREAD).filter((request) => request.query.get("cursor") === null).length;
    expect(firstPageReads()).toBe(1);
    await pollTick();
    await pollTick();
    expect(firstPageReads()).toBe(1);
    expect(page).toBeGreaterThan(2);
  });
});

describe("the review loop", () => {
  it("reserves an item, shows its target, and says when the reservation ends", async () => {
    const { api } = renderApp(PAGE, routes());
    await screen.findByRole("heading", { name: "answer the customer" });
    await screen.findByText(/where is my order/);
    expect(api.requestsTo("GET /runs/{run_id}")[0]?.query.get("trace_id")).toBe(TRACE_ID);
    expect(screen.getByText(/^Reserved until/).textContent).toMatch(/\d{2}:\d{2}:\d{2}/);
    expect(api.requestsTo(NEXT)).toHaveLength(1);
    expect(api.requestsTo(NEXT)[0]?.body).toEqual({});
  });

  it("renders one control per rubric item, by its config", async () => {
    renderApp(PAGE, routes());
    const score = await quality();
    expect(score.getAttribute("type")).toBe("number");
    expect(screen.getByRole("combobox", { name: "Score" })).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "Value" })).toBeTruthy();
    expect(screen.getByText("How good was it?")).toBeTruthy();
    expect(screen.getByText("required")).toBeTruthy();
  });

  it("refuses a required item left empty, and a score outside its range, in place", async () => {
    const { api } = renderApp(PAGE, routes());
    await quality();
    fireEvent.click(submitButton());
    await screen.findByText("This item needs an answer.");
    fireEvent.change(await quality(), { target: { value: "2" } });
    fireEvent.click(submitButton());
    await screen.findByText("Enter a number from 0 to 1.");
    expect(api.requestsTo(SUBMIT)).toHaveLength(0);
  });

  it("refuses a half-typed number instead of saving the review without it", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({ rubric_items: [rubricItem({ feedback_key: "quality" })] }),
      }),
    );
    // A browser gives `1e` an empty value and flags it: happy-dom has no such input.
    const score = await quality();
    Object.defineProperty(score, "validity", { configurable: true, value: { badInput: true } });
    fireEvent.click(submitButton());
    await screen.findByText("Enter a number.");
    expect(api.requestsTo(SUBMIT)).toHaveLength(0);
  });

  it("submits typed scores, then goes to the next item", async () => {
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : runItem({ id: OTHER_ITEM_ID });
        },
      }),
    );
    fireEvent.change(await quality(), { target: { value: "0.5" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Score" }), { target: { value: "1" } });
    fireEvent.change(screen.getByRole("textbox", { name: "Value" }), { target: { value: "ok" } });
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)[0]?.path).toBe(
      `/annotation-queues/${QUEUE_ID}/items/${ITEM_ID}/submit`,
    );
    expect(api.requestsTo(SUBMIT)[0]?.body).toEqual({
      status: "completed",
      add_to_dataset: false,
      scores: [
        { key: "quality", score: 0.5 },
        { key: "tone", score: 1 },
        { key: "note", value: "ok" },
      ],
    });
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(2));
  });

  it("words each result differently, so a second Saved reaches a screen reader", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return runItem({ id: served === 1 ? ITEM_ID : OTHER_ITEM_ID });
        },
      }),
    );
    fireEvent.change(await quality(), { target: { value: "0.5" } });
    fireEvent.click(submitButton());
    const first = await screen.findByText("Saved.");
    expect(first.tagName).toBe("OUTPUT");
    await waitFor(() => expect(first.textContent).toContain("1 item this visit."));
    fireEvent.change(await quality(), { target: { value: "0.6" } });
    fireEvent.click(submitButton());
    await waitFor(() => expect(first.textContent).toContain("2 items this visit."));
    expect(first.textContent).toContain("Saved.");
  });

  it("sends skipped with no scores and nothing copied", async () => {
    const { api } = renderApp(PAGE, routes());
    await quality();
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    await screen.findByText("Skipped.");
    expect(api.requestsTo(SUBMIT)[0]?.body).toEqual({
      status: "skipped",
      scores: [],
      add_to_dataset: false,
    });
  });

  it("copies the run to a dataset only when asked, naming the destination", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () =>
          queue({ rubric_items: [], default_dataset_id: DATASET_ID }),
      }),
    );
    fireEvent.click(await screen.findByRole("checkbox", { name: "Add this run to a dataset" }));
    await screen.findByLabelText("Dataset");
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)[0]?.body).toEqual({
      status: "completed",
      scores: [],
      add_to_dataset: true,
      add_to_dataset_id: DATASET_ID,
    });
  });

  it("keeps the review when the chosen dataset has gone, and asks for another", async () => {
    let gone = true;
    const { api } = renderApp(
      PAGE,
      routes({
        [SUBMIT]: () =>
          gone
            ? new ApiFailure(404, "not_found", "dataset not found")
            : { item: runItem({ status: "completed" }), feedback: [] },
      }),
    );
    const score = (await quality()) as HTMLInputElement;
    fireEvent.change(score, { target: { value: "0.7" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "Add this run to a dataset" }));
    const picker = (await screen.findByLabelText("Dataset")) as HTMLSelectElement;
    fireEvent.change(picker, { target: { value: DATASET_ID } });
    fireEvent.click(submitButton());
    await screen.findByText(/That dataset has gone/);
    expect(screen.getByText("dataset not found")).toBeTruthy();
    expect(score.value).toBe("0.7");
    expect(picker.value).toBe("");
    expect(screen.queryByRole("button", { name: "Next item" })).toBeNull();
    expect(screen.getByRole("button", { name: "Skip" })).toBeTruthy();
    expect(api.requestsTo(NEXT)).toHaveLength(1);

    fireEvent.change(picker, { target: { value: DATASET_ID } });
    expect(screen.queryByText(/That dataset has gone/)).toBeNull();
    gone = false;
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)).toHaveLength(2);
  });

  it("drops the failure of a gone dataset when the copy is unticked", async () => {
    renderApp(
      PAGE,
      routes({ [SUBMIT]: () => new ApiFailure(404, "not_found", "dataset not found") }),
    );
    fireEvent.change(await quality(), { target: { value: "0.7" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "Add this run to a dataset" }));
    fireEvent.change(await screen.findByLabelText("Dataset"), { target: { value: DATASET_ID } });
    fireEvent.click(submitButton());
    await screen.findByText(/That dataset has gone/);
    fireEvent.click(screen.getByRole("checkbox", { name: "Add this run to a dataset" }));
    expect(screen.queryByText("dataset not found")).toBeNull();
  });

  it("treats a 404 without a copy as the item having gone, whatever it says", async () => {
    renderApp(
      PAGE,
      routes({ [SUBMIT]: () => new ApiFailure(404, "not_found", "dataset not found") }),
    );
    fireEvent.change(await quality(), { target: { value: "0.7" } });
    fireEvent.click(submitButton());
    expect(await screen.findByRole("button", { name: "Next item" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Skip" })).toBeNull();
  });

  it("offers no dataset copy on a thread", async () => {
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        "GET /projects/{project_id}/threads/{thread_id}": () => ({
          thread: {
            thread_id: "support-thread-1",
            project_id: "p",
            turn_count: 1,
            rootless_turn_count: 0,
            error_count: 0,
            rootless_error_turn_count: 0,
            first_start_time: "2026-11-01T00:00:00Z",
            last_start_time: "2026-11-01T00:00:00Z",
          },
          turns: [run({ inputs_preview: "hello there" })],
          rootless_traces: [],
          next_cursor: null,
        }),
      }),
    );
    await screen.findByText("hello there");
    expect(screen.queryByRole("checkbox", { name: "Add this run to a dataset" })).toBeNull();
  });

  it("sends the stored reviewer's name, and a new name only from the next item", async () => {
    window.localStorage.setItem("orrery.reviewer", "ada");
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : runItem({ id: OTHER_ITEM_ID });
        },
      }),
    );
    await quality();
    expect(api.requestsTo(NEXT)[0]?.body).toEqual({ reviewer: "ada" });
    fireEvent.change(screen.getByLabelText("Reviewer (optional)"), { target: { value: "grace" } });
    expect(window.localStorage.getItem("orrery.reviewer")).toBe("grace");
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    await screen.findByText("Skipped.");
    expect(api.requestsTo(SUBMIT)[0]?.body).toMatchObject({ reviewer: "ada" });
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(2));
    expect(api.requestsTo(NEXT)[1]?.body).toEqual({ reviewer: "grace" });
  });

  it("sends the reviewer's name on a completed review, as well as on a skip", async () => {
    window.localStorage.setItem("orrery.reviewer", "ada");
    const { api } = renderApp(PAGE, routes());
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)[0]?.body).toMatchObject({
      status: "completed",
      reviewer: "ada",
    });
  });

  it("sends one review however often Submit or Skip is pressed while it is on its way", async () => {
    const { api } = renderApp(PAGE, routes({ [SUBMIT]: () => new Promise(() => {}) }));
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    const sending = await screen.findByRole("button", { name: "Sending ..." });
    fireEvent.click(sending);
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo(SUBMIT)).toHaveLength(1);
  });

  it("asks for a dataset when the copy is ticked and none is chosen", async () => {
    const { api } = renderApp(PAGE, routes());
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("checkbox", { name: "Add this run to a dataset" }));
    await screen.findByLabelText("Dataset");
    fireEvent.click(submitButton());
    await screen.findByText("Choose a dataset.");
    expect(api.requestsTo(SUBMIT)).toHaveLength(0);
  });

  it("reads the queue again after a 404, so its counts are not stale", async () => {
    const { api } = renderApp(
      PAGE,
      routes({ [SUBMIT]: () => new ApiFailure(404, "not_found", "annotation item not found") }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    const reads = api.requestsTo("GET /annotation-queues/{queue_id}").length;
    fireEvent.click(submitButton());
    await screen.findByRole("button", { name: "Next item" });
    await waitFor(() =>
      expect(api.requestsTo("GET /annotation-queues/{queue_id}").length).toBeGreaterThan(reads),
    );
  });

  it("renews the reservation by reserving again", async () => {
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return runItem({ reserved_until: `2099-01-01T1${served}:00:00Z` });
        },
      }),
    );
    await quality();
    fireEvent.click(screen.getByRole("button", { name: "Renew" }));
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(2));
    await waitFor(() =>
      expect(screen.getByText(/Reserved until/).querySelector("time")?.dateTime).toContain(
        "T12:00:00",
      ),
    );
  });

  it("says a renewal brought a different item, and that the answers went with the old one", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : runItem({ id: OTHER_ITEM_ID });
        },
      }),
    );
    fireEvent.change(await quality(), { target: { value: "0.7" } });
    fireEvent.click(screen.getByRole("button", { name: "Renew" }));
    await screen.findByText(/this is a different item/);
    expect(screen.getByText(/this is a different item/).textContent).toContain("not kept");
    await waitFor(() =>
      expect((screen.getByLabelText("Score (0 to 1)") as HTMLInputElement).value).toBe(""),
    );
  });

  it("says a renewal found nothing left, and hands focus to a control that stays", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : undefined;
        },
      }),
    );
    await quality();
    const renew = screen.getByRole("button", { name: "Renew" });
    renew.focus();
    fireEvent.click(renew);
    await screen.findByText("Nothing left to review");
    await screen.findByText(/no item is free for you/);
    await waitFor(() =>
      expect(document.activeElement).toBe(
        screen.getAllByRole("link", { name: "Back to the queue" })[0],
      ),
    );
  });

  it("puts a renewal's new end time where a screen reader hears it", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return runItem({ reserved_until: `2099-01-01T1${served}:00:00Z` });
        },
      }),
    );
    await quality();
    fireEvent.click(screen.getByRole("button", { name: "Renew" }));
    const note = await screen.findByText(/^Reservation renewed until \d{2}:\d{2}:\d{2}\.$/);
    expect(note.tagName).toBe("OUTPUT");
  });

  it("says nothing about a renewal that failed, and leaves the form as it was", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : new ApiFailure(500, "internal", "boom");
        },
      }),
    );
    await quality();
    fireEvent.click(screen.getByRole("button", { name: "Renew" }));
    await screen.findByText(/may be out of date/);
    expect(screen.queryByText(/renewed/)).toBeNull();
    expect(screen.queryByText(/different item/)).toBeNull();
  });

  it("reads Nothing left to review for a 204", async () => {
    renderApp(PAGE, routes({ [NEXT]: () => undefined }));
    expect(await screen.findByText("Nothing left to review")).toBeTruthy();
  });

  it("moves on when another reviewer holds the item, and says so", async () => {
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : undefined;
        },
        [SUBMIT]: () => new ApiFailure(409, "conflict", "another reviewer holds this item"),
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await screen.findByText(/Another reviewer holds that item/);
    await screen.findByText("Nothing left to review");
    expect(api.requestsTo(NEXT)).toHaveLength(2);
    expect(screen.getByText("req-test")).toBeTruthy();
  });

  it("reads the queue again after a 409, so its counts are not stale", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        [SUBMIT]: () => new ApiFailure(409, "conflict", "the item was already submitted"),
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    const reads = api.requestsTo("GET /annotation-queues/{queue_id}").length;
    fireEvent.click(submitButton());
    await screen.findByText(/Another reviewer holds that item/);
    await waitFor(() =>
      expect(api.requestsTo("GET /annotation-queues/{queue_id}").length).toBeGreaterThan(reads),
    );
  });

  it("marks the rubric item a 400 names, and keeps the answers", async () => {
    renderApp(
      PAGE,
      routes({
        [SUBMIT]: () =>
          new ApiFailure(400, "validation", "that score does not fit", {
            details: { field: "scores.quality" },
          }),
      }),
    );
    const score = await quality();
    fireEvent.change(score, { target: { value: "0.5" } });
    fireEvent.click(submitButton());
    await screen.findByText("that score does not fit");
    expect(score.getAttribute("aria-invalid")).toBe("true");
    expect((score as HTMLInputElement).value).toBe("0.5");
  });

  it("shows a 400 on no rubric item where the action was", async () => {
    renderApp(
      PAGE,
      routes({
        [SUBMIT]: () =>
          new ApiFailure(400, "validation", "keys must belong to the rubric", {
            details: { field: "scores" },
          }),
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    expect(await screen.findByText("keys must belong to the rubric")).toBeTruthy();
  });

  it("offers Next item when the item has gone, and stops when the queue has", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1
            ? runItem()
            : new ApiFailure(404, "not_found", "annotation queue not found");
        },
        [SUBMIT]: () => new ApiFailure(404, "not_found", "annotation item not found"),
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    fireEvent.click(await screen.findByRole("button", { name: "Next item" }));
    await screen.findByText("annotation queue not found");
    expect(screen.getByRole("link", { name: "Back to the queue" })).toBeTruthy();
  });

  it("says the queue has gone when it went during the review, instead of waiting on", async () => {
    let reads = 0;
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () => {
          reads += 1;
          return reads === 1
            ? queue({ rubric_items: RUBRIC })
            : new ApiFailure(404, "not_found", "annotation queue not found");
        },
        [NEXT]: () => {
          served += 1;
          return served === 1
            ? runItem()
            : new ApiFailure(404, "not_found", "annotation queue not found");
        },
        [SUBMIT]: () => new ApiFailure(404, "not_found", "annotation queue not found"),
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    const next = await screen.findByRole("button", { name: "Next item" });
    await waitFor(() =>
      expect(api.requestsTo("GET /annotation-queues/{queue_id}").length).toBeGreaterThan(1),
    );
    await screen.findByText(/may be out of date/);
    fireEvent.click(next);
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(2));
    await screen.findByRole("alert");
    expect(screen.queryByText("Finding the next item ...")).toBeNull();
  });

  it("goes on reviewing when reading the queue again fails, and says it may be stale", async () => {
    let reads = 0;
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /annotation-queues/{queue_id}": () => {
          reads += 1;
          return reads === 1
            ? queue({ rubric_items: RUBRIC })
            : new ApiFailure(500, "internal", "queue down");
        },
        [NEXT]: () => {
          served += 1;
          return runItem({ id: served === 1 ? ITEM_ID : OTHER_ITEM_ID });
        },
      }),
    );
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(2));
    await screen.findByText(/may be out of date/);
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(3));
    expect(api.requestsTo(SUBMIT)).toHaveLength(2);
  });

  it("shows a target that cannot be read and allows only a skip", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () => new ApiFailure(404, "not_found", "project is gone"),
      }),
    );
    await screen.findByText("project is gone");
    await screen.findByText(/can only be skipped/);
    expect(submitButton().getAttribute("aria-disabled")).toBe("true");
    // Answered in full, so nothing but the unreadable target can refuse this Submit.
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(api.requestsTo(SUBMIT)).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    await waitFor(() => expect(api.requestsTo(SUBMIT)).toHaveLength(1));
  });

  it("shows a Submit that cannot work as dimmed, with the reason above it", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () => new ApiFailure(404, "not_found", "project is gone"),
      }),
    );
    const note = await screen.findByText(/can only be skipped/);
    const submit = submitButton();
    expect(submit.className.split(" ")).toContain("text-muted");
    expect(submit.className.split(" ")).not.toContain("solid");
    expect(screen.getByRole("button", { name: "Skip" }).className.split(" ")).toContain(
      "text-mark",
    );
    expect(submit.getAttribute("aria-describedby")).toBe(note.id);
    expect(note.compareDocumentPosition(submit) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("does not score blind on a key whose config has gone: free text instead", async () => {
    const { api } = renderApp(PAGE, routes({ "GET /feedback-configs": () => ({ items: [] }) }));
    const fields = await screen.findAllByRole("textbox", { name: "Value" });
    expect(fields).toHaveLength(3);
    fireEvent.change(fields[0] as HTMLElement, { target: { value: "not scored" } });
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)[0]?.body).toMatchObject({
      scores: [{ key: "quality", value: "not scored" }],
    });
  });

  it("shows an open run as running with no duration, and keeps reading it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { api } = renderApp(
        PAGE,
        routes({
          "GET /runs/{run_id}": () =>
            runDetail({ status: "pending", end_time: null, latency_ms: 1234 }),
        }),
      );
      await screen.findByText("running");
      const facts = screen.getByText("Duration").parentElement;
      expect(facts?.textContent).toContain("-");
      expect(facts?.textContent).not.toContain("1.2");
      await waitFor(() => expect(api.requestsTo("GET /runs/{run_id}").length).toBeGreaterThan(1), {
        timeout: 8000,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("says an open run has no output yet, and when its last event came", async () => {
    vi.useFakeTimers({
      now: new Date("2026-11-01T10:00:00Z"),
      shouldAdvanceTime: true,
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    try {
      renderApp(
        PAGE,
        routes({
          "GET /runs/{run_id}": () =>
            runDetail({
              status: "pending",
              end_time: null,
              outputs: undefined,
              last_received_at: "2026-11-01T08:00:00Z",
            }),
        }),
      );
      await screen.findByText("running");
      const output = screen.getByRole("region", { name: "Output" });
      expect(within(output).getByText("No output yet")).toBeTruthy();
      expect(screen.getByText("Last event").parentElement?.textContent).toContain("2 h ago");
    } finally {
      vi.useRealTimers();
    }
  });

  it("says a closed run's missing output was not recorded, with no last event", async () => {
    renderApp(PAGE, routes({ "GET /runs/{run_id}": () => runDetail({ outputs: undefined }) }));
    await screen.findByRole("heading", { name: "answer the customer" });
    const output = screen.getByRole("region", { name: "Output" });
    expect(within(output).getByText("Not recorded.")).toBeTruthy();
    expect(screen.queryByText("Last event")).toBeNull();
  });

  it("shows an offloaded input as text and loads it only when asked", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          runDetail({
            inputs: {
              offloaded: true,
              preview: '{"question": "opening words',
              size_bytes: 100_000,
            },
          }),
        "GET /runs/{run_id}/payloads/{field}": () => new RawReply('{"question":"the whole"}'),
      }),
    );
    await screen.findByText(/opening words/);
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(0);
    fireEvent.click(await screen.findByRole("button", { name: /Load the full input, 97.7 KiB/ }));
    await screen.findByText(/the whole/);
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")[0]?.path).toBe(
      `/runs/${RUN_ID}/payloads/inputs`,
    );
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")[0]?.query.get("trace_id")).toBe(
      TRACE_ID,
    );
  });

  it("keeps a payload number exactly as it was stored", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          new RawReply(
            `{"id":"${RUN_ID}","trace_id":"t","project_id":"p","name":"n","status":"success","inputs":{"value":{"amount":1.10000000000000000001},"offloaded":false}}`,
          ),
      }),
    );
    expect(await screen.findByText(/1\.10000000000000000001/)).toBeTruthy();
  });

  it("shows a run's error in accent, as text", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          runDetail({
            status: "error",
            error: { value: "tool <b>failed</b>", offloaded: false },
          }),
      }),
    );
    const error = await screen.findByText("tool <b>failed</b>");
    expect(error.className).toContain("text-accent");
  });

  it("shows the start of an offloaded error and loads the whole of it on request", async () => {
    const { api } = renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          runDetail({
            status: "error",
            error: { offloaded: true, preview: "first words of the failure", size_bytes: 100_000 },
          }),
        "GET /runs/{run_id}/payloads/{field}": () => new RawReply('"the whole failure"'),
      }),
    );
    expect((await screen.findByText("first words of the failure")).className).toContain(
      "text-accent",
    );
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: /Load the full error, 97.7 KiB/ }));
    expect((await screen.findByText("the whole failure")).className).toContain("text-accent");
    expect(api.requestsTo("GET /runs/{run_id}/payloads/{field}")[0]?.path).toBe(
      `/runs/${RUN_ID}/payloads/error`,
    );
  });

  it("draws no empty box for an offloaded error with no preview", async () => {
    renderApp(
      PAGE,
      routes({
        "GET /runs/{run_id}": () =>
          runDetail({ status: "error", error: { offloaded: true, size_bytes: 100_000 } }),
      }),
    );
    await screen.findByRole("button", { name: /Load the full error/ });
    expect(document.querySelector(".bg-soft")).toBeNull();
  });

  it("keeps a thread's turns, page by page", async () => {
    let page = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        "GET /projects/{project_id}/threads/{thread_id}": () => {
          page += 1;
          return {
            thread: {
              thread_id: "support-thread-1",
              project_id: "p",
              turn_count: 2,
              rootless_turn_count: 0,
              error_count: 0,
              rootless_error_turn_count: 0,
              first_start_time: "2026-11-01T00:00:00Z",
              last_start_time: "2026-11-01T00:00:00Z",
            },
            turns: [run({ name: `turn ${page}` })],
            rootless_traces: [],
            next_cursor: page === 1 ? "next" : null,
          };
        },
      }),
    );
    await screen.findByText("turn 1");
    fireEvent.click(screen.getByRole("button", { name: "Load more turns" }));
    await screen.findByText("turn 2");
    expect(screen.getByText("turn 1")).toBeTruthy();
  });

  it("hands focus to Back to the queue when a submit takes the form away", async () => {
    renderApp(PAGE, routes({ [NEXT]: () => runItem() }));
    fireEvent.change(await quality(), { target: { value: "1" } });
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(document.activeElement).toBe(screen.getByRole("link", { name: "Back to the queue" }));
  });

  it("shows a reservation that fails, with Try again starting a new round", async () => {
    let fail = true;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => (fail ? new ApiFailure(500, "internal", "boom") : runItem()),
      }),
    );
    await screen.findByText("boom");
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await quality();
    expect(api.requestsTo(NEXT)).toHaveLength(2);
  });

  it("keeps the item when a renewal fails, and says it may be stale", async () => {
    let served = 0;
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return served === 1 ? runItem() : new ApiFailure(500, "internal", "boom");
        },
      }),
    );
    const score = await quality();
    fireEvent.change(score, { target: { value: "0.5" } });
    fireEvent.click(screen.getByRole("button", { name: "Renew" }));
    await screen.findByText(/may be out of date/);
    expect((screen.getByLabelText("Score (0 to 1)") as HTMLInputElement).value).toBe("0.5");
  });

  it("keeps a failed submit's answers and offers Try again where it was", async () => {
    let fail = true;
    const { api } = renderApp(
      PAGE,
      routes({
        [SUBMIT]: () =>
          fail
            ? new ApiFailure(500, "internal", "boom")
            : { item: runItem({ status: "completed" }), feedback: [] },
      }),
    );
    const score = await quality();
    fireEvent.change(score, { target: { value: "0.5" } });
    fireEvent.click(submitButton());
    await screen.findByText("boom");
    expect((score as HTMLInputElement).value).toBe("0.5");
    fail = false;
    fireEvent.click(submitButton());
    await screen.findByText("Saved.");
    expect(api.requestsTo(SUBMIT)).toHaveLength(2);
  });

  it("says the rubric cannot be read rather than offering free text for every key", async () => {
    let fail = true;
    renderApp(
      PAGE,
      routes({
        "GET /feedback-configs": () =>
          fail ? new ApiFailure(500, "internal", "configs down") : { items: CONFIGS },
      }),
    );
    await screen.findByText("configs down");
    expect(screen.queryByRole("textbox", { name: "Value" })).toBeNull();
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await quality()).toBeTruthy();
  });

  it("shows a thread that cannot be read and allows only a skip", async () => {
    renderApp(
      PAGE,
      routes({
        [NEXT]: () => threadItem(),
        "GET /projects/{project_id}/threads/{thread_id}": () =>
          new ApiFailure(404, "not_found", "thread is gone"),
      }),
    );
    await screen.findByText("thread is gone");
    await screen.findByText(/can only be skipped/);
    expect(submitButton().getAttribute("aria-disabled")).toBe("true");
  });

  it("keeps a too-long name typed mid-review out of the next reservation", async () => {
    let served = 0;
    const { api } = renderApp(
      PAGE,
      routes({
        [NEXT]: () => {
          served += 1;
          return runItem({ id: served === 1 ? ITEM_ID : OTHER_ITEM_ID });
        },
      }),
    );
    await quality();
    fireEvent.change(screen.getByLabelText("Reviewer (optional)"), {
      target: { value: "x".repeat(257) },
    });
    await screen.findByText(/Keep the name to 256 bytes/);
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    await screen.findByText("Skipped.");
    await screen.findByRole("button", { name: "Find the next item" });
    expect(api.requestsTo(NEXT)).toHaveLength(1);
  });

  it("shows the loading state while the queue is read", async () => {
    renderApp(PAGE, routes({ "GET /annotation-queues/{queue_id}": () => new Promise(() => {}) }));
    expect(await screen.findByText("Loading ...")).toBeTruthy();
  });

  it("keeps a too-long stored name from reserving, and asks to change it", async () => {
    window.localStorage.setItem("orrery.reviewer", "x".repeat(257));
    const { api } = renderApp(PAGE, routes());
    await screen.findByText(/Keep the name to 256 bytes/);
    expect(api.requestsTo(NEXT)).toHaveLength(0);
    fireEvent.change(screen.getByLabelText("Reviewer (optional)"), { target: { value: "ada" } });
    fireEvent.click(screen.getByRole("button", { name: "Find the next item" }));
    await waitFor(() => expect(api.requestsTo(NEXT)).toHaveLength(1));
    expect(api.requestsTo(NEXT)[0]?.body).toEqual({ reviewer: "ada" });
  });
});
